use std::collections::HashMap;
use std::error::Error;
use std::os::unix::io::AsRawFd;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::{debug, info, trace, warn};

/// Monitor info from Hyprland
#[derive(Debug, Clone)]
struct HyprlandMonitor {
    name: String,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    scale: f64,
}

/// Window info from Hyprland
#[derive(Debug, Clone)]
struct HyprlandWindow {
    class: String,
    title: String,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    monitor_id: i64,
}

/// Query Hyprland for monitor layout
fn get_hyprland_monitors() -> Option<Vec<HyprlandMonitor>> {
    let output = Command::new("hyprctl")
        .args(["monitors", "-j"])
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let json_str = String::from_utf8(output.stdout).ok()?;
    let monitors: serde_json::Value = serde_json::from_str(&json_str).ok()?;

    let mut result = Vec::new();
    for mon in monitors.as_array()? {
        let name = mon.get("name")?.as_str()?.to_string();
        let x = mon.get("x")?.as_i64()? as i32;
        let y = mon.get("y")?.as_i64()? as i32;
        let width = mon.get("width")?.as_u64()? as u32;
        let height = mon.get("height")?.as_u64()? as u32;
        let scale = mon.get("scale")?.as_f64()?;

        result.push(HyprlandMonitor {
            name,
            x,
            y,
            width,
            height,
            scale,
        });
    }

    debug!("Hyprland monitors: {:?}", result);
    Some(result)
}

/// Query Hyprland for window list
fn get_hyprland_windows() -> Option<Vec<HyprlandWindow>> {
    let output = Command::new("hyprctl")
        .args(["clients", "-j"])
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let json_str = String::from_utf8(output.stdout).ok()?;
    let windows: serde_json::Value = serde_json::from_str(&json_str).ok()?;

    let mut result = Vec::new();
    for win in windows.as_array()? {
        let class = win.get("class")?.as_str()?.to_string();
        let title = win.get("title")?.as_str()?.to_string();
        let at = win.get("at")?.as_array()?;
        let size = win.get("size")?.as_array()?;

        let x = at.get(0)?.as_i64()? as i32;
        let y = at.get(1)?.as_i64()? as i32;
        let width = size.get(0)?.as_u64()? as u32;
        let height = size.get(1)?.as_u64()? as u32;
        let monitor_id = win.get("monitor").and_then(|m| m.as_i64()).unwrap_or(0);

        result.push(HyprlandWindow {
            class,
            title,
            x,
            y,
            width,
            height,
            monitor_id,
        });
    }

    Some(result)
}

/// Calculate virtual screen dimensions from monitors
fn get_virtual_screen_size() -> Option<(u32, u32)> {
    let monitors = get_hyprland_monitors()?;

    let mut max_x = 0i32;
    let mut max_y = 0i32;
    for mon in &monitors {
        let logical_w = (mon.width as f64 / mon.scale) as i32;
        let logical_h = (mon.height as f64 / mon.scale) as i32;
        max_x = max_x.max(mon.x + logical_w);
        max_y = max_y.max(mon.y + logical_h);
    }

    Some((max_x as u32, max_y as u32))
}

/// Find matching window by size and return geometry info
fn find_window_geometry(
    capture_width: u32,
    capture_height: u32,
) -> Option<(i32, i32, u32, u32, u32, u32)> {
    let windows = get_hyprland_windows()?;
    let monitors = get_hyprland_monitors()?;
    let (virtual_w, virtual_h) = get_virtual_screen_size()?;

    // Find window that matches the captured size
    // PipeWire captures in physical pixels, Hyprland reports logical pixels
    // So we need to scale the window size by the monitor's scale factor
    let matching = windows.iter().find(|w| {
        // Get the monitor's scale factor for this window
        let scale = monitors
            .iter()
            .find(|m| {
                // Match by monitor ID (index in monitors list)
                monitors.iter().position(|mon| std::ptr::eq(mon, *m)) == Some(w.monitor_id as usize)
            })
            .map(|m| m.scale)
            .unwrap_or(1.0);

        // Scale window logical size to physical pixels
        let physical_w = (w.width as f64 * scale).round() as u32;
        let physical_h = (w.height as f64 * scale).round() as u32;

        // Allow some tolerance for rounding
        let w_diff = (physical_w as i32 - capture_width as i32).abs();
        let h_diff = (physical_h as i32 - capture_height as i32).abs();

        w_diff <= 2 && h_diff <= 2
    })?;

    debug!(
        "Matched window '{}' ({}): pos=({},{}) size={}x{}, virtual screen={}x{}",
        matching.title,
        matching.class,
        matching.x,
        matching.y,
        matching.width,
        matching.height,
        virtual_w,
        virtual_h
    );

    Some((
        matching.x,
        matching.y,
        matching.width,
        matching.height,
        virtual_w,
        virtual_h,
    ))
}

/// Find matching monitor by resolution and calculate total virtual screen size
fn find_monitor_geometry(
    capture_width: u32,
    capture_height: u32,
) -> Option<(i32, i32, u32, u32, u32, u32)> {
    let monitors = get_hyprland_monitors()?;

    // Find monitor that matches the captured resolution (physical pixels)
    let matching = monitors
        .iter()
        .find(|m| m.width == capture_width && m.height == capture_height)?;

    // Calculate total virtual screen dimensions (in logical pixels for input)
    let mut max_x = 0i32;
    let mut max_y = 0i32;
    for mon in &monitors {
        let logical_w = (mon.width as f64 / mon.scale) as i32;
        let logical_h = (mon.height as f64 / mon.scale) as i32;
        max_x = max_x.max(mon.x + logical_w);
        max_y = max_y.max(mon.y + logical_h);
    }

    let logical_w = (matching.width as f64 / matching.scale) as u32;
    let logical_h = (matching.height as f64 / matching.scale) as u32;

    debug!(
        "Matched monitor '{}': pos=({},{}) logical={}x{}, virtual screen={}x{}",
        matching.name, matching.x, matching.y, logical_w, logical_h, max_x, max_y
    );

    Some((
        matching.x,
        matching.y,
        logical_w,
        logical_h,
        max_x as u32,
        max_y as u32,
    ))
}

use dbus::{
    arg::{OwnedFd, PropMap, RefArg, Variant},
    blocking::{Proxy, SyncConnection},
    message::{MatchRule, MessageType},
    Message,
};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app::AppSink;

use crate::capturable::{Capturable, Geometry, Recorder};
use crate::video::PixelProvider;

use crate::capturable::remote_desktop_dbus::{
    OrgFreedesktopPortalRemoteDesktop, OrgFreedesktopPortalRequestResponse,
    OrgFreedesktopPortalScreenCast,
};

#[derive(Debug, Clone, Copy)]
struct PwStreamInfo {
    path: u64,
    source_type: u64,
    width: u32,
    height: u32,
    position_x: u32,
    position_y: u32,
}

#[derive(Debug)]
pub struct DBusError(String);

impl std::fmt::Display for DBusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self(s) = self;
        write!(f, "{}", s)
    }
}

impl Error for DBusError {}

#[derive(Debug)]
pub struct GStreamerError(String);

impl std::fmt::Display for GStreamerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self(s) = self;
        write!(f, "{}", s)
    }
}

impl Error for GStreamerError {}

#[derive(Clone)]
pub struct PipeWireCapturable {
    // connection needs to be kept alive for recording
    dbus_conn: Arc<SyncConnection>,
    fd: OwnedFd,
    path: u64,
    source_type: u64,
    width: u32,
    height: u32,
    position_x: u32,
    position_y: u32,
}

impl PipeWireCapturable {
    fn new(conn: Arc<SyncConnection>, fd: OwnedFd, stream: PwStreamInfo) -> Self {
        Self {
            dbus_conn: conn,
            fd,
            path: stream.path,
            source_type: stream.source_type,
            width: stream.width,
            height: stream.height,
            position_x: stream.position_x,
            position_y: stream.position_y,
        }
    }
}

impl std::fmt::Debug for PipeWireCapturable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "PipeWireCapturable {{dbus: {}, fd: {}, path: {}, source_type: {}}}",
            self.dbus_conn.unique_name(),
            self.fd.as_raw_fd(),
            self.path,
            self.source_type
        )
    }
}

impl Capturable for PipeWireCapturable {
    fn name(&self) -> String {
        let type_str = match self.source_type {
            1 => "Desktop",
            2 => "Window",
            _ => "Unknown",
        };
        format!("Pipewire {}, path: {}", type_str, self.path)
    }

    fn geometry(&self) -> Result<Geometry, Box<dyn Error>> {
        // For PipeWire on Wayland, calculate proper screen-relative coordinates
        // Try to use Hyprland monitor info for accurate positioning

        if let Some((mon_x, mon_y, logical_w, logical_h, virtual_w, virtual_h)) =
            find_monitor_geometry(self.width, self.height)
        {
            // Use Hyprland monitor info for accurate geometry
            let x = mon_x as f64 / virtual_w as f64;
            let y = mon_y as f64 / virtual_h as f64;
            let width = logical_w as f64 / virtual_w as f64;
            let height = logical_h as f64 / virtual_h as f64;

            info!("PipeWireCapturable geometry (Hyprland monitor): at ({},{}) logical {}x{}, virtual {}x{}, rel=({:.4},{:.4},{:.4},{:.4})",
                mon_x, mon_y, logical_w, logical_h, virtual_w, virtual_h, x, y, width, height);

            return Ok(Geometry::Relative(x, y, width, height));
        }

        // Try to match a window by size
        if let Some((win_x, win_y, win_w, win_h, virtual_w, virtual_h)) =
            find_window_geometry(self.width, self.height)
        {
            // Use Hyprland window info for accurate geometry
            let x = win_x as f64 / virtual_w as f64;
            let y = win_y as f64 / virtual_h as f64;
            let width = win_w as f64 / virtual_w as f64;
            let height = win_h as f64 / virtual_h as f64;

            info!("PipeWireCapturable geometry (Hyprland window): at ({},{}) size {}x{}, virtual {}x{}, rel=({:.4},{:.4},{:.4},{:.4})",
                win_x, win_y, win_w, win_h, virtual_w, virtual_h, x, y, width, height);

            return Ok(Geometry::Relative(x, y, width, height));
        }

        // Fallback: use PipeWire position info and heuristics
        // Common virtual screen sizes for multi-monitor setups
        let common_virtual_widths = [1920, 2560, 3440, 3840, 5120, 7680];
        let common_virtual_heights = [1080, 1440, 2160];

        // Estimate virtual screen dimensions based on capturable position and size
        // If position is (0,0), it's likely fullscreen or first monitor
        let estimated_virtual_width = if self.position_x == 0 && self.position_y == 0 {
            // Could be fullscreen or first monitor - use capturable size
            self.width
        } else {
            // Try to find a common virtual width that makes sense
            *common_virtual_widths
                .iter()
                .find(|&&w| {
                    w >= self.width && (self.position_x as f64 + self.width as f64) <= w as f64
                })
                .unwrap_or(&self.width)
        };

        let estimated_virtual_height = if self.position_x == 0 && self.position_y == 0 {
            self.height
        } else {
            *common_virtual_heights
                .iter()
                .find(|&&h| {
                    h >= self.height && (self.position_y as f64 + self.height as f64) <= h as f64
                })
                .unwrap_or(&self.height)
        };

        // Calculate relative coordinates (0.0-1.0) based on estimated virtual screen
        let x = self.position_x as f64 / estimated_virtual_width as f64;
        let y = self.position_y as f64 / estimated_virtual_height as f64;
        let width = self.width as f64 / estimated_virtual_width as f64;
        let height = self.height as f64 / estimated_virtual_height as f64;

        info!("PipeWireCapturable geometry: captured pos=({},{}) size={}x{}, estimated virtual={}x{}, rel=({:.4},{:.4},{:.4},{:.4})",
            self.position_x, self.position_y, self.width, self.height,
            estimated_virtual_width, estimated_virtual_height, x, y, width, height);

        Ok(Geometry::Relative(x, y, width, height))
    }

    fn virtual_screen_dimensions(&self) -> Option<(u32, u32)> {
        // Return virtual screen dimensions for coordinate transformation
        // This is used by UInputDevice to properly scale coordinates

        // Try to use Hyprland monitor info for accurate dimensions
        if let Some((_, _, _, _, virtual_w, virtual_h)) =
            find_monitor_geometry(self.width, self.height)
        {
            return Some((virtual_w, virtual_h));
        }

        // Fallback: use heuristics
        // Common virtual screen sizes for multi-monitor setups
        let common_virtual_widths = [1920, 2560, 3440, 3840, 5120, 7680];
        let common_virtual_heights = [1080, 1440, 2160];

        let estimated_virtual_width = if self.position_x == 0 && self.position_y == 0 {
            // Fullscreen or first monitor - use capturable size
            self.width
        } else {
            // Find a common virtual width that accommodates this capturable
            *common_virtual_widths
                .iter()
                .find(|&&w| w >= self.width && (self.position_x + self.width) <= w)
                .unwrap_or(&(self.width + self.position_x).max(self.width * 2))
        };

        let estimated_virtual_height = if self.position_x == 0 && self.position_y == 0 {
            self.height
        } else {
            *common_virtual_heights
                .iter()
                .find(|&&h| h >= self.height && (self.position_y + self.height) <= h)
                .unwrap_or(&(self.height + self.position_y).max(self.height * 2))
        };

        Some((estimated_virtual_width, estimated_virtual_height))
    }

    fn before_input(&mut self) -> Result<(), Box<dyn Error>> {
        Ok(())
    }

    fn recorder(&self, _capture_cursor: bool) -> Result<Box<dyn Recorder>, Box<dyn Error>> {
        Ok(Box::new(PipeWireRecorder::new(self.clone())?))
    }
}

pub struct PipeWireRecorder {
    buffer: Option<gst::MappedBuffer<gst::buffer::Readable>>,
    buffer_cropped: Vec<u8>,
    pix_fmt: String,
    is_cropped: bool,
    pipeline: gst::Pipeline,
    appsink: AppSink,
    width: usize,
    height: usize,
}

impl PipeWireRecorder {
    pub fn new(capturable: PipeWireCapturable) -> Result<Self, Box<dyn Error>> {
        let pipeline = gst::Pipeline::new();

        let src = gst::ElementFactory::make("pipewiresrc").build()?;
        src.set_property("fd", &capturable.fd.as_raw_fd());
        src.set_property("path", &format!("{}", capturable.path));

        // For some reason pipewire blocks on destruction of AppSink if this is not set to true,
        // see: https://gitlab.freedesktop.org/pipewire/pipewire/-/issues/982
        src.set_property("always-copy", &true);

        let sink = gst::ElementFactory::make("appsink").build()?;
        sink.set_property("drop", &true);
        sink.set_property("max-buffers", &1u32);

        pipeline.add_many(&[&src, &sink])?;
        src.link(&sink)?;
        let appsink = sink
            .dynamic_cast::<AppSink>()
            .map_err(|_| GStreamerError("Sink element is expected to be an appsink!".into()))?;
        let mut caps = gst::Caps::new_empty();
        caps.merge_structure(gst::structure::Structure::from_iter(
            "video/x-raw",
            [("format", "BGRx".into())],
        ));
        caps.merge_structure(gst::structure::Structure::from_iter(
            "video/x-raw",
            [("format", "RGBx".into())],
        ));
        appsink.set_caps(Some(&caps));

        pipeline.set_state(gst::State::Playing)?;
        Ok(Self {
            pipeline,
            appsink,
            buffer: None,
            pix_fmt: "".into(),
            width: 0,
            height: 0,
            buffer_cropped: vec![],
            is_cropped: false,
        })
    }
}

impl Recorder for PipeWireRecorder {
    fn capture(&mut self) -> Result<PixelProvider<'_>, Box<dyn Error>> {
        if let Some(sample) = self
            .appsink
            .try_pull_sample(gst::ClockTime::from_mseconds(16))
        {
            let cap = sample.caps().unwrap().structure(0).unwrap();
            let w: i32 = cap.value("width")?.get()?;
            let h: i32 = cap.value("height")?.get()?;
            self.pix_fmt = cap.value("format")?.get()?;
            let w = w as usize;
            let h = h as usize;
            let buf = sample
                .buffer_owned()
                .ok_or_else(|| GStreamerError("Failed to get owned buffer.".into()))?;
            let mut crop = buf
                .meta::<gstreamer_video::VideoCropMeta>()
                .map(|m| m.rect());
            // only crop if necessary
            if Some((0, 0, w as u32, h as u32)) == crop {
                crop = None;
            }
            let buf = buf
                .into_mapped_buffer_readable()
                .map_err(|_| GStreamerError("Failed to map buffer.".into()))?;
            let buf_size = buf.size();
            // BGRx is 4 bytes per pixel
            if buf_size != (w * h * 4) {
                // for some reason the width and height of the caps do not guarantee correct buffer
                // size, so ignore those buffers, see:
                // https://gitlab.freedesktop.org/pipewire/pipewire/-/issues/985
                trace!(
                    "Size of mapped buffer: {} does NOT match size of capturable {}x{}@BGRx, \
                    dropping it!",
                    buf_size,
                    w,
                    h
                );
            } else {
                // Copy region specified by crop into self.buffer_cropped
                // TODO: Figure out if ffmpeg provides a zero copy alternative
                if let Some((x_off, y_off, w_crop, h_crop)) = crop {
                    let x_off = x_off as usize;
                    let y_off = y_off as usize;
                    let w_crop = w_crop as usize;
                    let h_crop = h_crop as usize;
                    self.buffer_cropped.clear();
                    let data = buf.as_slice();
                    // BGRx is 4 bytes per pixel
                    self.buffer_cropped.reserve(w_crop * h_crop * 4);
                    for y in y_off..(y_off + h_crop) {
                        let i = 4 * (w * y + x_off);
                        self.buffer_cropped.extend(&data[i..i + 4 * w_crop]);
                    }
                    self.width = w_crop;
                    self.height = h_crop;
                } else {
                    self.width = w;
                    self.height = h;
                }
                self.is_cropped = crop.is_some();
                self.buffer = Some(buf);
            }
        } else {
            trace!("No new buffer available, falling back to previous one.");
        }
        if self.buffer.is_none() {
            return Err(Box::new(GStreamerError("No buffer available!".into())));
        }
        let buf = if self.is_cropped {
            self.buffer_cropped.as_slice()
        } else {
            self.buffer.as_ref().unwrap().as_slice()
        };
        match self.pix_fmt.as_str() {
            "BGRx" => Ok(PixelProvider::BGR0(self.width, self.height, buf)),
            "RGBx" => Ok(PixelProvider::RGB0(self.width, self.height, buf)),
            _ => unreachable!(),
        }
    }
}

impl Drop for PipeWireRecorder {
    fn drop(&mut self) {
        if let Err(err) = self.pipeline.set_state(gst::State::Null) {
            warn!("Failed to stop GStreamer pipeline: {}.", err);
        }
    }
}

fn handle_response<F>(
    portal: Proxy<&SyncConnection>,
    path: dbus::Path<'static>,
    context: Arc<Mutex<CallBackContext>>,
    mut f: F,
) -> Result<dbus::channel::Token, dbus::Error>
where
    F: FnMut(
            OrgFreedesktopPortalRequestResponse,
            Proxy<&SyncConnection>,
            &Message,
            Arc<Mutex<CallBackContext>>,
        ) -> Result<(), Box<dyn Error>>
        + Send
        + Sync
        + 'static,
{
    let mut m = MatchRule::new();
    m.path = Some(path);
    m.msg_type = Some(MessageType::Signal);
    m.sender = Some("org.freedesktop.portal.Desktop".into());
    m.interface = Some("org.freedesktop.portal.Request".into());
    portal
        .connection
        .add_match(m, move |r: OrgFreedesktopPortalRequestResponse, c, m| {
            let portal = get_portal(c);
            debug!("Response from DBus: response: {:?}, message: {:?}", r, m);
            match r.response {
                0 => {}
                1 => {
                    context.lock().unwrap().failure = true;
                    warn!(
                        "DBus response: User cancelled interaction. \
                        Make sure to approve screen capture permission dialog."
                    );
                    return true;
                }
                c => {
                    context.lock().unwrap().failure = true;
                    warn!("DBus response: Unknown error, code: {}.", c);
                    return true;
                }
            }
            if let Err(err) = f(r, portal, m, context.clone()) {
                context.lock().unwrap().failure = true;
                warn!("Error requesting screen capture via dbus: {}", err);
            }
            true
        })
}

fn get_portal(conn: &SyncConnection) -> Proxy<'_, &SyncConnection> {
    conn.with_proxy(
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        Duration::from_millis(1000),
    )
}

fn streams_from_response(response: &OrgFreedesktopPortalRequestResponse) -> Vec<PwStreamInfo> {
    (move || {
        Some(
            response
                .results
                .get("streams")?
                .as_iter()?
                .next()?
                .as_iter()?
                .filter_map(|stream| {
                    let mut itr = stream.as_iter()?;
                    let path = itr.next()?.as_u64()?;
                    let dict_entry = itr.next()?;
                    debug!(
                        "Stream {}: dict_entry type: {:?}",
                        path,
                        dict_entry.as_i64()
                    );
                    debug!(
                        "Stream {}: dict_entry has iter: {}",
                        path,
                        dict_entry.as_iter().is_some()
                    );

                    let (keys, values): (Vec<(usize, &dyn RefArg)>, Vec<(usize, &dyn RefArg)>) =
                        dict_entry
                            .as_iter()?
                            .enumerate()
                            .partition(|(i, _)| i % 2 == 0);

                    debug!(
                        "Stream {}: keys count: {}, values count: {}",
                        path,
                        keys.len(),
                        values.len()
                    );
                    let attributes = keys
                        .iter()
                        .filter_map(|(_, key)| Some(key.as_str()?.to_owned()))
                        .zip(
                            values
                                .iter()
                                .map(|(_, arg)| *arg)
                                .collect::<Vec<&dyn RefArg>>(),
                        )
                        .collect::<HashMap<String, &dyn RefArg>>();

                    debug!(
                        "Stream {}: attributes keys: {:?}",
                        path,
                        attributes.keys().collect::<Vec<_>>()
                    );
                    let size_value = attributes.get("size");
                    debug!("Stream {}: size value: {:?}", path, size_value);
                    debug!(
                        "Stream {}: size value as_i64: {:?}",
                        path,
                        size_value.and_then(|v| v.as_i64())
                    );
                    debug!(
                        "Stream {}: size value has iter: {}",
                        path,
                        size_value.map_or(false, |v| v.as_iter().is_some())
                    );

                    let size = size_value
                        .and_then(|v| {
                            v.as_iter().and_then(|mut iter| {
                                let first = iter.next()?;
                                // The array is nested - first element IS the array [5120, 1440]
                                // So we need to iterate over it to get individual integers
                                let mut array_iter = first.as_iter()?;

                                let width_elem = array_iter.next()?;
                                let width = width_elem
                                    .as_i64()
                                    .map(|i| i as u64)
                                    .or_else(|| width_elem.as_u64())
                                    .ok_or("cannot extract width")
                                    .ok()? as u32;

                                let height_elem = array_iter.next()?;
                                let height = height_elem
                                    .as_i64()
                                    .map(|i| i as u64)
                                    .or_else(|| height_elem.as_u64())
                                    .ok_or("cannot extract height")
                                    .ok()? as u32;

                                Some((width, height))
                            })
                        })
                        .unwrap_or_else(|| (1, 1));

                    let position_value = attributes.get("position");
                    debug!("Stream {}: position value: {:?}", path, position_value);

                    // Log source_type for debugging multi-monitor issues
                    let source_type_val = attributes.get("source_type");
                    debug!(
                        "Stream {}: source_type value: {:?} (1=MONITOR, 2=WINDOW, 4=VIRTUAL)",
                        path,
                        source_type_val.and_then(|v| v.as_u64())
                    );

                    let (position_x, position_y) = position_value
                        .and_then(|v| {
                            v.as_iter().and_then(|mut iter| {
                                let first = iter.next()?;
                                // The array is nested - first element IS the array [0, 0]
                                let mut array_iter = first.as_iter()?;

                                let x_elem = array_iter.next()?;
                                let x = x_elem
                                    .as_i64()
                                    .map(|i| i as u64)
                                    .or_else(|| x_elem.as_u64())
                                    .ok_or("cannot extract x")
                                    .ok()? as u32;

                                let y_elem = array_iter.next()?;
                                let y = y_elem
                                    .as_i64()
                                    .map(|i| i as u64)
                                    .or_else(|| y_elem.as_u64())
                                    .ok_or("cannot extract y")
                                    .ok()? as u32;

                                Some((x, y))
                            })
                        })
                        .unwrap_or_else(|| (0, 0));

                    let stream_info = PwStreamInfo {
                        path,
                        source_type: attributes
                            .get("source_type")
                            .map_or(Some(0), |v| v.as_u64())?,
                        width: size.0,
                        height: size.1,
                        position_x,
                        position_y,
                    };
                    debug!(
                        "Stream {}: FINAL parsed info: pos=({},{}) size={}x{} source_type={}",
                        path, position_x, position_y, size.0, size.1, stream_info.source_type
                    );
                    Some(stream_info)
                })
                .collect::<Vec<PwStreamInfo>>(),
        )
    })()
    .unwrap_or_default()
}

// mostly inspired by https://gitlab.gnome.org/snippets/19 and
// https://gitlab.gnome.org/-/snippets/39
struct CallBackContext {
    capture_cursor: bool,
    session: dbus::Path<'static>,
    streams: Vec<PwStreamInfo>,
    fd: Option<OwnedFd>,
    restore_token: Option<String>,
    has_remote_desktop: bool,
    failure: bool,
}

fn on_create_session_response(
    r: OrgFreedesktopPortalRequestResponse,
    portal: Proxy<&SyncConnection>,
    _msg: &Message,
    context: Arc<Mutex<CallBackContext>>,
) -> Result<(), Box<dyn Error>> {
    debug!("on_create_session_response");
    let session: dbus::Path = r
        .results
        .get("session_handle")
        .ok_or_else(|| {
            DBusError(format!(
                "Failed to obtain session_handle from response: {:?}",
                r
            ))
        })?
        .as_str()
        .ok_or_else(|| DBusError("Failed to convert session_handle to string.".into()))?
        .to_string()
        .into();

    context.lock().unwrap().session = session.clone();
    if context.lock().unwrap().has_remote_desktop {
        select_devices(portal, context)
    } else {
        select_sources(portal, context)
    }
}

fn select_devices(
    portal: Proxy<&SyncConnection>,
    context: Arc<Mutex<CallBackContext>>,
) -> Result<(), Box<dyn Error>> {
    let mut args: PropMap = HashMap::new();
    let t: usize = rand::random();
    args.insert(
        "handle_token".to_string(),
        Variant(Box::new(format!("weylus{t}"))),
    );

    // TODO
    //args.insert(
    //    "restore_token".to_string(),
    //    Variant(Box::new(format!("weylus{t}"))),
    //);

    // persist modes:
    // 0: Do not persist (default)
    // 1: Permissions persist as long as the application is running
    // 2: Permissions persist until explicitly revoked
    args.insert("persist_mode".to_string(), Variant(Box::new(2 as u32)));

    // device types
    // 1: KEYBOARD
    // 2: POINTER
    // 4: TOUCHSCREEN
    let device_types = portal.available_device_types()?;
    debug!("Available device types: {device_types}.");
    args.insert("types".to_string(), Variant(Box::new(device_types)));

    let path = portal.select_devices(context.lock().unwrap().session.clone(), args)?;
    handle_response(portal, path, context, |_, portal, _, context| {
        select_sources(portal, context)
    })?;
    Ok(())
}

fn select_sources(
    portal: Proxy<&SyncConnection>,
    context: Arc<Mutex<CallBackContext>>,
) -> Result<(), Box<dyn Error>> {
    debug!("select_sources");
    let mut args: PropMap = HashMap::new();

    let t: usize = rand::random();
    args.insert(
        "handle_token".to_string(),
        Variant(Box::new(format!("weylus{t}"))),
    );
    // https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.ScreenCast.html#org-freedesktop-portal-screencast-selectsources
    // allow multiple sources
    args.insert("multiple".into(), Variant(Box::new(true)));

    // 1: MONITOR
    // 2: WINDOW
    // 4: VIRTUAL
    let source_types = portal.available_source_types()?;
    debug!("Available source types: {source_types}.");
    args.insert("types".into(), Variant(Box::new(source_types)));

    let capture_cursor = context.lock().unwrap().capture_cursor;
    // 1: Hidden. The cursor is not part of the screen cast stream.
    // 2: Embedded: The cursor is embedded as part of the stream buffers.
    // 4: Metadata: The cursor is not part of the screen cast stream, but sent as PipeWire stream metadata.
    let cursor_mode = if capture_cursor { 2u32 } else { 1u32 };

    let is_plasma = std::env::var("DESKTOP_SESSION").map_or(false, |s| s.contains("plasma"));
    if is_plasma && capture_cursor {
        // Warn the user if capturing the cursor is tried on kde as this can crash
        // kwin_wayland and tear down the plasma desktop, see:
        // https://bugs.kde.org/show_bug.cgi?id=435042
        warn!(
            "You are attempting to capture the cursor under KDE Plasma, this may crash your \
                    desktop, see https://bugs.kde.org/show_bug.cgi?id=435042 for details! \
                    You have been warned."
        );
    }
    args.insert("cursor_mode".into(), Variant(Box::new(cursor_mode)));

    let path = portal.select_sources(context.lock().unwrap().session.clone(), args)?;
    handle_response(portal, path, context, on_select_sources_response)?;
    Ok(())
}

fn on_select_sources_response(
    _r: OrgFreedesktopPortalRequestResponse,
    portal: Proxy<&SyncConnection>,
    _msg: &Message,
    context: Arc<Mutex<CallBackContext>>,
) -> Result<(), Box<dyn Error>> {
    debug!("on_select_sources_response");
    let mut args: PropMap = HashMap::new();
    let t: usize = rand::random();
    args.insert(
        "handle_token".to_string(),
        Variant(Box::new(format!("weylus{t}"))),
    );
    let path = if context.lock().unwrap().has_remote_desktop {
        OrgFreedesktopPortalRemoteDesktop::start(
            &portal,
            context.lock().unwrap().session.clone(),
            "",
            args,
        )?
    } else {
        OrgFreedesktopPortalScreenCast::start(
            &portal,
            context.lock().unwrap().session.clone(),
            "",
            args,
        )?
    };
    handle_response(portal, path, context, on_start_response)?;
    Ok(())
}

fn on_start_response(
    r: OrgFreedesktopPortalRequestResponse,
    portal: Proxy<&SyncConnection>,
    _msg: &Message,
    context: Arc<Mutex<CallBackContext>>,
) -> Result<(), Box<dyn Error>> {
    debug!("on_start_response");
    let mut context = context.lock().unwrap();
    context.streams.append(&mut streams_from_response(&r));
    let session = context.session.clone();
    context
        .fd
        .replace(portal.open_pipe_wire_remote(session.clone(), HashMap::new())?);
    if let Some(Some(t)) = r.results.get("restore_token").map(|t| t.as_str()) {
        context.restore_token = Some(t.to_string());
    }
    dbg!(&context.restore_token);
    if context.has_remote_desktop {
        debug!("Remote Desktop Session started");
    } else {
        debug!("Screen Cast Session started");
    }
    Ok(())
}

fn request_remote_desktop(
    capture_cursor: bool,
) -> Result<(SyncConnection, OwnedFd, Vec<PwStreamInfo>), Box<dyn Error>> {
    let conn = SyncConnection::new_session()?;
    let portal = get_portal(&conn);

    // Disabled for KDE plasma due to https://bugs.kde.org/show_bug.cgi?id=484996
    // List of supported DEs: https://wiki.archlinux.org/title/XDG_Desktop_Portal#List_of_backends_and_interfaces
    let has_remote_desktop =
        std::env::var("DESKTOP_SESSION").map_or(false, |s| s.contains("gnome"));

    let context = CallBackContext {
        capture_cursor,
        session: Default::default(),
        streams: Default::default(),
        fd: None,
        restore_token: None,
        has_remote_desktop,
        failure: false,
    };
    let context = Arc::new(Mutex::new(context));

    let mut args: PropMap = HashMap::new();
    let t1: usize = rand::random();
    let t2: usize = rand::random();
    args.insert(
        "session_handle_token".to_string(),
        Variant(Box::new(format!("weylus{t1}"))),
    );
    args.insert(
        "handle_token".to_string(),
        Variant(Box::new(format!("weylus{t2}"))),
    );
    let path = if has_remote_desktop {
        OrgFreedesktopPortalRemoteDesktop::create_session(&portal, args)?
    } else {
        OrgFreedesktopPortalScreenCast::create_session(&portal, args)?
    };
    handle_response(portal, path, context.clone(), on_create_session_response)?;

    // wait 3 minutes for user interaction
    for _ in 0..1800 {
        conn.process(Duration::from_millis(100))?;
        let context = context.lock().unwrap();
        // Once we got a file descriptor we are done!
        if context.fd.is_some() {
            break;
        }

        if context.failure {
            break;
        }
    }
    let context = context.lock().unwrap();
    if context.fd.is_some() && !context.streams.is_empty() {
        Ok((conn, context.fd.clone().unwrap(), context.streams.clone()))
    } else {
        Err(Box::new(DBusError(
            "Failed to obtain screen capture.".into(),
        )))
    }
}

pub fn get_capturables(capture_cursor: bool) -> Result<Vec<PipeWireCapturable>, Box<dyn Error>> {
    let (conn, fd, streams) = request_remote_desktop(capture_cursor)?;
    let conn = Arc::new(conn);
    Ok(streams
        .into_iter()
        .map(|s| PipeWireCapturable::new(conn.clone(), fd.clone(), s))
        .collect())
}
