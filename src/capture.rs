use std::fs;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use chrono::Local;
use gtk4::cairo::{Format, ImageSurface};
use gtk4::gdk_pixbuf::{Colorspace, Pixbuf};
use gtk4::gio;
use gtk4::glib;
use wayland_client::protocol::{wl_buffer, wl_output, wl_registry, wl_shm, wl_shm_pool};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1, zwlr_screencopy_manager_v1,
};

#[derive(Clone)]
pub struct CapturedFrame {
    pub width: i32,
    pub height: i32,
    /// Little-endian BGRA pixels (Cairo ARgb32 format, opaque alpha = 255).
    pub bgra: Vec<u8>,
}

impl CapturedFrame {
    pub fn to_surface(&self) -> Result<ImageSurface, String> {
        ImageSurface::create_for_data(
            self.bgra.clone(),
            Format::ARgb32,
            self.width,
            self.height,
            self.width * 4,
        )
        .map_err(|e| format!("failed to create cairo surface: {e}"))
    }

    pub fn crop(&self, x: i32, y: i32, w: i32, h: i32) -> Result<Self, String> {
        let x0 = x.clamp(0, self.width);
        let y0 = y.clamp(0, self.height);
        let x1 = (x + w).clamp(0, self.width);
        let y1 = (y + h).clamp(0, self.height);
        let cw = x1 - x0;
        let ch = y1 - y0;
        if cw <= 0 || ch <= 0 {
            return Err("selection area is empty".to_string());
        }

        let mut out = vec![0u8; (cw * ch * 4) as usize];
        let src_stride = (self.width * 4) as usize;
        let dst_stride = (cw * 4) as usize;
        for row in 0..ch as usize {
            let src_off = (y0 as usize + row) * src_stride + (x0 as usize) * 4;
            let dst_off = row * dst_stride;
            out[dst_off..dst_off + dst_stride]
                .copy_from_slice(&self.bgra[src_off..src_off + dst_stride]);
        }

        Ok(Self {
            width: cw,
            height: ch,
            bgra: out,
        })
    }

    pub fn save_png(&self, path: &Path) -> Result<(), String> {
        let mut rgba = vec![0u8; self.bgra.len()];
        for (src, dst) in self.bgra.chunks_exact(4).zip(rgba.chunks_exact_mut(4)) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = src[3];
        }
        let pixbuf = Pixbuf::from_bytes(
            &glib::Bytes::from_owned(rgba),
            Colorspace::Rgb,
            true,
            8,
            self.width,
            self.height,
            self.width * 4,
        );
        pixbuf
            .savev(path, "png", &[])
            .map_err(|e| format!("failed to write PNG: {e}"))
    }
}

struct ScreencopyState {
    shm: Option<wl_shm::WlShm>,
    output: Option<wl_output::WlOutput>,
    screencopy_mgr: Option<zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1>,
    frame_info: Option<(wl_shm::Format, u32, u32, u32)>,
    y_invert: bool,
    ready: bool,
    failed: bool,
    shm_fd: Option<OwnedFd>,
    shm_size: usize,
    _pool: Option<wl_shm_pool::WlShmPool>,
    _buffer: Option<wl_buffer::WlBuffer>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for ScreencopyState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_shm" => {
                    state.shm = Some(registry.bind::<wl_shm::WlShm, _, _>(name, 1, qh, ()));
                }
                "wl_output" if state.output.is_none() => {
                    state.output = Some(registry.bind::<wl_output::WlOutput, _, _>(
                        name,
                        version.min(4),
                        qh,
                        (),
                    ));
                }
                "zwlr_screencopy_manager_v1" => {
                    state.screencopy_mgr = Some(
                        registry.bind::<zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1, _, _>(
                            name,
                            version.min(3),
                            qh,
                            (),
                        ),
                    );
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_shm::WlShm, ()> for ScreencopyState {
    fn event(
        _: &mut Self,
        _: &wl_shm::WlShm,
        _: wl_shm::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_output::WlOutput, ()> for ScreencopyState {
    fn event(
        _: &mut Self,
        _: &wl_output::WlOutput,
        _: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1, ()> for ScreencopyState {
    fn event(
        _: &mut Self,
        _: &zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
        _: zwlr_screencopy_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_shm_pool::WlShmPool, ()> for ScreencopyState {
    fn event(
        _: &mut Self,
        _: &wl_shm_pool::WlShmPool,
        _: wl_shm_pool::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for ScreencopyState {
    fn event(
        _: &mut Self,
        _: &wl_buffer::WlBuffer,
        _: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1, ()> for ScreencopyState {
    fn event(
        state: &mut Self,
        frame: &zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer {
                format,
                width,
                height,
                stride,
            } => {
                if let WEnum::Value(fmt) = format {
                    if matches!(
                        fmt,
                        wl_shm::Format::Argb8888
                            | wl_shm::Format::Xrgb8888
                            | wl_shm::Format::Abgr8888
                            | wl_shm::Format::Xbgr8888
                    ) {
                        state.frame_info = Some((fmt, width, height, stride));
                    }
                }
            }
            zwlr_screencopy_frame_v1::Event::BufferDone => {
                let Some((fmt, width, height, stride)) = state.frame_info else {
                    state.failed = true;
                    return;
                };
                let Some(shm) = state.shm.as_ref() else {
                    state.failed = true;
                    return;
                };
                let size = (stride as usize) * (height as usize);
                let Ok(fd) = create_shm_fd(size) else {
                    state.failed = true;
                    return;
                };
                let pool = shm.create_pool(
                    unsafe { std::os::fd::BorrowedFd::borrow_raw(fd.as_raw_fd()) },
                    size as i32,
                    qh,
                    (),
                );
                let buffer = pool.create_buffer(
                    0,
                    width as i32,
                    height as i32,
                    stride as i32,
                    fmt,
                    qh,
                    (),
                );
                frame.copy(&buffer);
                state.shm_fd = Some(fd);
                state.shm_size = size;
                state._pool = Some(pool);
                state._buffer = Some(buffer);
            }
            zwlr_screencopy_frame_v1::Event::Flags { flags } => {
                if let WEnum::Value(f) = flags {
                    state.y_invert = f.contains(zwlr_screencopy_frame_v1::Flags::YInvert);
                }
            }
            zwlr_screencopy_frame_v1::Event::Ready { .. } => {
                state.ready = true;
            }
            zwlr_screencopy_frame_v1::Event::Failed => {
                state.failed = true;
            }
            _ => {}
        }
    }
}

fn create_shm_fd(size: usize) -> Result<OwnedFd, String> {
    let cname = c"slick-shot";
    let fd = unsafe { libc::memfd_create(cname.as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err("memfd_create failed".to_string());
    }
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    if unsafe { libc::ftruncate(owned.as_raw_fd(), size as libc::off_t) } < 0 {
        return Err("ftruncate failed".to_string());
    }
    Ok(owned)
}

pub fn capture_screen() -> Result<CapturedFrame, String> {
    let conn =
        Connection::connect_to_env().map_err(|e| format!("failed to connect to Wayland: {e}"))?;
    let display = conn.display();
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();

    let mut state = ScreencopyState {
        shm: None,
        output: None,
        screencopy_mgr: None,
        frame_info: None,
        y_invert: false,
        ready: false,
        failed: false,
        shm_fd: None,
        shm_size: 0,
        _pool: None,
        _buffer: None,
    };

    display.get_registry(&qh, ());
    queue
        .roundtrip(&mut state)
        .map_err(|e| format!("Wayland roundtrip failed: {e}"))?;

    let mgr = state
        .screencopy_mgr
        .as_ref()
        .ok_or_else(|| "compositor does not support zwlr_screencopy_manager_v1".to_string())?;
    let output = state
        .output
        .as_ref()
        .ok_or_else(|| "no wl_output found".to_string())?;

    let _frame = mgr.capture_output(0, output, &qh, ());
    while !state.ready && !state.failed {
        queue
            .blocking_dispatch(&mut state)
            .map_err(|e| format!("Wayland dispatch failed: {e}"))?;
    }

    if state.failed {
        return Err("screencopy capture failed".to_string());
    }

    let (fmt, width, height, stride) = state
        .frame_info
        .ok_or_else(|| "missing frame buffer info".to_string())?;
    let fd = state
        .shm_fd
        .take()
        .ok_or_else(|| "missing shm fd".to_string())?;
    let ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            state.shm_size,
            libc::PROT_READ,
            libc::MAP_SHARED,
            fd.as_raw_fd(),
            0,
        )
    };
    if ptr == libc::MAP_FAILED {
        return Err("mmap failed".to_string());
    }

    let raw = unsafe { std::slice::from_raw_parts(ptr as *const u8, state.shm_size) };
    let w = width as usize;
    let h = height as usize;
    let s = stride as usize;
    let mut bgra = vec![0u8; w * h * 4];

    for y in 0..h {
        let src_y = if state.y_invert { h - 1 - y } else { y };
        let src_row = &raw[src_y * s..src_y * s + w * 4];
        let dst_row = &mut bgra[y * w * 4..(y + 1) * w * 4];
        match fmt {
            wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888 => {
                // Little-endian [B, G, R, A/X]
                for x in 0..w {
                    let i = x * 4;
                    dst_row[i] = src_row[i];
                    dst_row[i + 1] = src_row[i + 1];
                    dst_row[i + 2] = src_row[i + 2];
                    dst_row[i + 3] = 255;
                }
            }
            wl_shm::Format::Abgr8888 | wl_shm::Format::Xbgr8888 => {
                // Little-endian [R, G, B, A/X] -> [B, G, R, 255]
                for x in 0..w {
                    let i = x * 4;
                    dst_row[i] = src_row[i + 2];
                    dst_row[i + 1] = src_row[i + 1];
                    dst_row[i + 2] = src_row[i];
                    dst_row[i + 3] = 255;
                }
            }
            _ => {}
        }
    }

    unsafe {
        libc::munmap(ptr, state.shm_size);
    }

    Ok(CapturedFrame {
        width: width as i32,
        height: height as i32,
        bgra,
    })
}

pub fn default_screenshot_path() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    let dir = home.join("Pictures").join("Screenshots");
    fs::create_dir_all(&dir).map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
    let ts = Local::now().format("%Y-%m-%d_%H-%M-%S");
    Ok(dir.join(format!("Screenshot_{ts}.png")))
}

pub fn copy_to_clipboard(path: &Path) {
    let Ok(bytes) = fs::read(path) else {
        return;
    };
    if let Ok(mut child) = Command::new("wl-copy")
        .args(["--type", "image/png"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(&bytes);
        }
        let _ = child.wait();
    }
}

pub fn notify_saved(path: &Path) {
    let Ok(conn) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
        return;
    };
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("Screenshot.png");
    let icon = path.to_string_lossy().into_owned();
    let body = format!("{file_name} (copied to clipboard)");
    let actions: Vec<String> = Vec::new();
    let hints: std::collections::HashMap<String, glib::Variant> = std::collections::HashMap::new();
    let params = (
        "SlickShot",
        0u32,
        icon,
        "Screenshot saved",
        body,
        actions,
        hints,
        5000i32,
    );
    let _ = conn.call_sync(
        Some("org.freedesktop.Notifications"),
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
        "Notify",
        Some(&params.into()),
        None,
        gio::DBusCallFlags::NONE,
        2000,
        gio::Cancellable::NONE,
    );
}
