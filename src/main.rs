mod capture;
mod overlay;

use std::cell::RefCell;
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::Application;

fn main() -> gtk4::glib::ExitCode {
    let full = std::env::args().any(|a| a == "--full" || a == "-f");

    let frame = match capture::capture_screen() {
        Ok(f) => f,
        Err(e) => {
            eprintln!("slick-shot: {e}");
            return gtk4::glib::ExitCode::FAILURE;
        }
    };

    if full {
        overlay::save_and_notify(&frame);
        return gtk4::glib::ExitCode::SUCCESS;
    }

    let app = Application::builder()
        .application_id("org.slickos.Shot")
        .build();

    let frame_cell = Rc::new(RefCell::new(Some(frame)));
    let frame_act = Rc::clone(&frame_cell);
    app.connect_activate(move |app| {
        if let Some(f) = frame_act.borrow_mut().take() {
            overlay::show_region_overlay(app, f);
        }
    });

    app.run_with_args::<&str>(&[])
}
