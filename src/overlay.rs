use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::gdk::{self, Key};
use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, Button, CssProvider, DrawingArea,
    EventControllerKey, GestureDrag, Label, Orientation, Overlay,
};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};

use crate::capture::{copy_to_clipboard, default_screenshot_path, notify_saved, CapturedFrame};

#[derive(Clone, Copy, Default)]
struct Selection {
    active: bool,
    start_x: f64,
    start_y: f64,
    cur_x: f64,
    cur_y: f64,
}

impl Selection {
    fn rect(&self) -> (f64, f64, f64, f64) {
        let x = self.start_x.min(self.cur_x);
        let y = self.start_y.min(self.cur_y);
        let w = (self.cur_x - self.start_x).abs();
        let h = (self.cur_y - self.start_y).abs();
        (x, y, w, h)
    }
}

pub fn show_region_overlay(app: &Application, frame: CapturedFrame) {
    load_theme();

    let window = ApplicationWindow::builder()
        .application(app)
        .title("slick-shot")
        .decorated(false)
        .build();
    window.add_css_class("slick-shot-window");

    window.init_layer_shell();
    window.set_layer(Layer::Overlay);
    window.set_keyboard_mode(KeyboardMode::Exclusive);
    window.set_exclusive_zone(-1);
    window.set_anchor(Edge::Top, true);
    window.set_anchor(Edge::Bottom, true);
    window.set_anchor(Edge::Left, true);
    window.set_anchor(Edge::Right, true);
    window.set_namespace("slick-shot");

    let surface = Rc::new(frame.to_surface().expect("valid screenshot surface"));
    let frame_rc = Rc::new(frame);
    let selection = Rc::new(RefCell::new(Selection::default()));
    let finished = Rc::new(Cell::new(false));

    let area = DrawingArea::new();
    area.set_hexpand(true);
    area.set_vexpand(true);
    area.set_cursor_from_name(Some("crosshair"));

    let surface_draw = Rc::clone(&surface);
    let sel_draw = Rc::clone(&selection);
    area.set_draw_func(move |_, cr, w, h| {
        let fw = surface_draw.width() as f64;
        let fh = surface_draw.height() as f64;
        let sx = w as f64 / fw;
        let sy = h as f64 / fh;

        // Draw frozen screenshot scaled to overlay
        cr.save().ok();
        cr.scale(sx, sy);
        let _ = cr.set_source_surface(&*surface_draw, 0.0, 0.0);
        let _ = cr.paint();
        cr.restore().ok();

        // Darken background
        cr.set_source_rgba(0.04, 0.06, 0.10, 0.48);
        cr.rectangle(0.0, 0.0, w as f64, h as f64);
        let _ = cr.fill();

        let sel = *sel_draw.borrow();
        if sel.active {
            let (rx, ry, rw, rh) = sel.rect();
            if rw >= 2.0 && rh >= 2.0 {
                // Reveal crisp un-dimmed region inside selection
                cr.save().ok();
                cr.rectangle(rx, ry, rw, rh);
                cr.clip();
                cr.scale(sx, sy);
                let _ = cr.set_source_surface(&*surface_draw, 0.0, 0.0);
                let _ = cr.paint();
                cr.restore().ok();

                // Border matching SlickOS glass style
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.88);
                cr.set_line_width(1.5);
                cr.rectangle(rx + 0.5, ry + 0.5, rw - 1.0, rh - 1.0);
                let _ = cr.stroke();

                // Live dimension pill
                let pw = (rw / sx).round() as i32;
                let ph = (rh / sy).round() as i32;
                let text = format!("{pw} × {ph}");
                cr.select_font_face(
                    "DejaVu Sans",
                    gtk4::cairo::FontSlant::Normal,
                    gtk4::cairo::FontWeight::Bold,
                );
                cr.set_font_size(12.0);
                if let Ok(ext) = cr.text_extents(&text) {
                    let pad_x = 10.0;
                    let box_w = ext.width() + pad_x * 2.0;
                    let box_h = 24.0;
                    let bx = rx;
                    let by = if ry > box_h + 8.0 {
                        ry - box_h - 6.0
                    } else {
                        ry + 6.0
                    };
                    cr.set_source_rgba(0.06, 0.09, 0.16, 0.80);
                    rounded_rect(cr, bx, by, box_w, box_h, 12.0);
                    let _ = cr.fill();
                    cr.set_source_rgba(1.0, 1.0, 1.0, 0.26);
                    cr.set_line_width(1.0);
                    rounded_rect(cr, bx + 0.5, by + 0.5, box_w - 1.0, box_h - 1.0, 12.0);
                    let _ = cr.stroke();
                    cr.set_source_rgba(1.0, 1.0, 1.0, 0.96);
                    cr.move_to(bx + pad_x, by + 16.0);
                    let _ = cr.show_text(&text);
                }
            }
        }
    });

    let drag = GestureDrag::new();
    let sel_begin = Rc::clone(&selection);
    let area_begin = area.clone();
    drag.connect_drag_begin(move |_, x, y| {
        *sel_begin.borrow_mut() = Selection {
            active: true,
            start_x: x,
            start_y: y,
            cur_x: x,
            cur_y: y,
        };
        area_begin.queue_draw();
    });

    let sel_upd = Rc::clone(&selection);
    let area_upd = area.clone();
    drag.connect_drag_update(move |_, dx, dy| {
        let mut s = sel_upd.borrow_mut();
        s.cur_x = s.start_x + dx;
        s.cur_y = s.start_y + dy;
        area_upd.queue_draw();
    });

    let sel_end = Rc::clone(&selection);
    let area_end = area.clone();
    let frame_end = Rc::clone(&frame_rc);
    let win_end = window.clone();
    let fin_end = Rc::clone(&finished);
    drag.connect_drag_end(move |_, dx, dy| {
        if fin_end.get() {
            return;
        }
        let (rx, ry, rw, rh) = {
            let mut s = sel_end.borrow_mut();
            s.cur_x = s.start_x + dx;
            s.cur_y = s.start_y + dy;
            s.rect()
        };
        if rw < 6.0 || rh < 6.0 {
            sel_end.borrow_mut().active = false;
            area_end.queue_draw();
            return;
        }
        fin_end.set(true);
        let aw = area_end.width().max(1) as f64;
        let ah = area_end.height().max(1) as f64;
        let sx = frame_end.width as f64 / aw;
        let sy = frame_end.height as f64 / ah;

        let cx = (rx * sx).round() as i32;
        let cy = (ry * sy).round() as i32;
        let cw = (rw * sx).round() as i32;
        let ch = (rh * sy).round() as i32;

        win_end.set_visible(false);
        if let Ok(cropped) = frame_end.crop(cx, cy, cw, ch) {
            save_and_notify(&cropped);
        }
        win_end.close();
    });
    area.add_controller(drag);

    // Floating glass toolbar at bottom center
    let toolbar = GtkBox::new(Orientation::Horizontal, 8);
    toolbar.add_css_class("shot-toolbar");
    toolbar.set_halign(Align::Center);
    toolbar.set_valign(Align::End);
    toolbar.set_margin_bottom(28);

    let area_btn = Button::with_label("Area");
    area_btn.add_css_class("shot-btn");
    area_btn.add_css_class("active");
    toolbar.append(&area_btn);

    let full_btn = Button::with_label("Full Screen");
    full_btn.add_css_class("shot-btn");
    let frame_full = Rc::clone(&frame_rc);
    let win_full = window.clone();
    let fin_full = Rc::clone(&finished);
    full_btn.connect_clicked(move |_| {
        if fin_full.get() {
            return;
        }
        fin_full.set(true);
        win_full.set_visible(false);
        save_and_notify(&frame_full);
        win_full.close();
    });
    toolbar.append(&full_btn);

    let cancel_btn = Button::with_label("Cancel");
    cancel_btn.add_css_class("shot-btn");
    cancel_btn.add_css_class("cancel");
    let win_cancel = window.clone();
    cancel_btn.connect_clicked(move |_| {
        win_cancel.close();
    });
    toolbar.append(&cancel_btn);

    let hint = Label::new(Some("Drag to select  •  Esc to cancel"));
    hint.add_css_class("shot-hint");
    toolbar.append(&hint);

    let overlay = Overlay::new();
    overlay.set_child(Some(&area));
    overlay.add_overlay(&toolbar);
    window.set_child(Some(&overlay));

    let keys = EventControllerKey::new();
    let win_esc = window.clone();
    keys.connect_key_pressed(move |_, key, _, _| {
        if key == Key::Escape {
            win_esc.close();
            return gtk4::glib::Propagation::Stop;
        }
        gtk4::glib::Propagation::Proceed
    });
    window.add_controller(keys);

    window.present();
}

pub fn save_and_notify(frame: &CapturedFrame) {
    match default_screenshot_path() {
        Ok(path) => {
            if let Err(e) = frame.save_png(&path) {
                eprintln!("slick-shot: {e}");
                return;
            }
            copy_to_clipboard(&path);
            notify_saved(&path);
        }
        Err(e) => eprintln!("slick-shot: {e}"),
    }
}

fn rounded_rect(cr: &gtk4::cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let d = std::f64::consts::PI / 180.0;
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -90.0 * d, 0.0 * d);
    cr.arc(x + w - r, y + h - r, r, 0.0 * d, 90.0 * d);
    cr.arc(x + r, y + h - r, r, 90.0 * d, 180.0 * d);
    cr.arc(x + r, y + r, r, 180.0 * d, 270.0 * d);
    cr.close_path();
}

fn load_theme() {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_default()
                .join(".config")
        });
    let is_light = std::fs::read_to_string(base.join("slickos/theme"))
        .unwrap_or_default()
        .trim()
        == "light";
    if let Some(settings) = gtk4::Settings::default() {
        settings.set_gtk_application_prefer_dark_theme(!is_light);
    }
    let provider = CssProvider::new();
    provider.load_from_string(if is_light {
        include_str!("style_light.css")
    } else {
        include_str!("style.css")
    });
    if let Some(display) = gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}
