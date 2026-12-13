use serde::{Deserialize, Serialize};
use thiserror::Error;

pub mod overlay;
pub use overlay::{ArrowAnimState, ArrowPhase, BoardOverlay, OverlayArrow};

#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("Screen capture is only supported on Windows")]
    UnsupportedPlatform,
    #[error("Invalid capture region: {0}")]
    InvalidRegion(String),
    #[error("Windows GDI capture error: {0}")]
    PlatformError(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorInfo {
    pub index: usize,
    pub name: String,
    pub rect: CaptureRect,
    pub is_primary: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowInfo {
    pub title: String,
    pub rect: CaptureRect,
    pub is_browser: bool,
}

/// Strictly in-memory RGBA framebuffer captured from the local desktop.
/// NEVER persisted to disk or transmitted over the network.
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: u32,
    pub height: u32,
    /// Tightly packed RGBA8888 pixels (len == width * height * 4).
    pub rgba: Vec<u8>,
}

impl CapturedFrame {
    #[inline]
    pub fn pixel_rgb(&self, x: u32, y: u32) -> [u8; 3] {
        let idx = ((y * self.width + x) as usize) * 4;
        [self.rgba[idx], self.rgba[idx + 1], self.rgba[idx + 2]]
    }

    pub fn crop(&self, rx: u32, ry: u32, rw: u32, rh: u32) -> Option<CapturedFrame> {
        if rw == 0 || rh == 0 || rx + rw > self.width || ry + rh > self.height {
            return None;
        }
        let mut rgba = Vec::with_capacity((rw * rh * 4) as usize);
        for y in ry..(ry + rh) {
            let start = ((y * self.width + rx) as usize) * 4;
            let end = start + (rw as usize) * 4;
            rgba.extend_from_slice(&self.rgba[start..end]);
        }
        Some(CapturedFrame {
            origin_x: self.origin_x + rx as i32,
            origin_y: self.origin_y + ry as i32,
            width: rw,
            height: rh,
            rgba,
        })
    }
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::ffi::OsString;
    use std::mem::size_of;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
        EnumDisplayMonitors, GetDC, GetDIBits, GetMonitorInfoW, ReleaseDC, SelectObject,
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HDC, HMONITOR, MONITORINFOEXW,
        SRCCOPY,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetCursorPos, GetSystemMetrics, GetWindowLongW, GetWindowRect,
        GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
        GWL_EXSTYLE, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
        WS_EX_TRANSPARENT,
    };

    const MONITORINFOF_PRIMARY: u32 = 1;

    unsafe extern "system" fn monitor_enum_proc(
        hmonitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let monitors = &mut *(data as *mut Vec<MonitorInfo>);
        let mut info: MONITORINFOEXW = std::mem::zeroed();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmonitor, &mut info.monitorInfo as *mut _) != 0 {
            let r = info.monitorInfo.rcMonitor;
            let width = (r.right - r.left).max(0) as u32;
            let height = (r.bottom - r.top).max(0) as u32;
            let nul_pos = info
                .szDevice
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(info.szDevice.len());
            let name = OsString::from_wide(&info.szDevice[..nul_pos])
                .to_string_lossy()
                .to_string();
            let idx = monitors.len();
            monitors.push(MonitorInfo {
                index: idx,
                name,
                rect: CaptureRect {
                    x: r.left,
                    y: r.top,
                    width,
                    height,
                },
                is_primary: (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0,
            });
        }
        1
    }

    unsafe extern "system" fn window_enum_proc(hwnd: HWND, data: LPARAM) -> BOOL {
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return 1;
        }
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return 1;
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let copied = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if copied <= 0 {
            return 1;
        }
        let title = OsString::from_wide(&buf[..copied as usize])
            .to_string_lossy()
            .trim()
            .to_string();
        if title.is_empty() || title.to_ascii_lowercase().starts_with("cheesly") {
            return 1;
        }
        let mut r: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut r) == 0 {
            return 1;
        }
        let w = (r.right - r.left).max(0) as u32;
        let h = (r.bottom - r.top).max(0) as u32;
        if w < 300 || h < 300 {
            return 1;
        }
        let lower = title.to_ascii_lowercase();
        let is_browser = lower.contains("chrome")
            || lower.contains("edge")
            || lower.contains("firefox")
            || lower.contains("brave")
            || lower.contains("opera")
            || lower.contains("vivaldi")
            || lower.contains("waterfox")
            || lower.contains("librewolf")
            || lower.contains("zen")
            || lower.contains("arc")
            || lower.contains("chess.com")
            || lower.contains("lichess")
            || lower.contains("chess");

        let windows = &mut *(data as *mut Vec<WindowInfo>);
        windows.push(WindowInfo {
            title,
            rect: CaptureRect {
                x: r.left,
                y: r.top,
                width: w,
                height: h,
            },
            is_browser,
        });
        1
    }

    unsafe extern "system" fn own_window_enum_proc(hwnd: HWND, data: LPARAM) -> BOOL {
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return 1;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid != GetCurrentProcessId() {
            return 1;
        }
        // Skip our click-through transparent board arrow overlay so it NEVER excludes the chessboard!
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE);
        if (ex_style & WS_EX_TRANSPARENT as i32) != 0 {
            return 1;
        }
        let mut r: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut r) != 0 {
            let w = (r.right - r.left).max(0) as u32;
            let h = (r.bottom - r.top).max(0) as u32;
            if w > 50 && h > 50 {
                let rects = &mut *(data as *mut Vec<CaptureRect>);
                rects.push(CaptureRect {
                    x: r.left,
                    y: r.top,
                    width: w,
                    height: h,
                });
            }
        }
        1
    }

    pub fn list_own_window_rects() -> Vec<CaptureRect> {
        let mut rects: Vec<CaptureRect> = Vec::new();
        unsafe {
            EnumWindows(
                Some(own_window_enum_proc),
                (&mut rects as *mut Vec<CaptureRect>) as LPARAM,
            );
        }
        rects
    }

    pub fn list_monitors() -> Vec<MonitorInfo> {
        let mut monitors: Vec<MonitorInfo> = Vec::new();
        unsafe {
            EnumDisplayMonitors(
                std::ptr::null_mut(),
                std::ptr::null(),
                Some(monitor_enum_proc),
                (&mut monitors as *mut Vec<MonitorInfo>) as LPARAM,
            );
        }
        monitors
    }

    /// Lists visible top-level windows in Z-order (front-most first), prioritizing open browsers.
    pub fn list_visible_windows() -> Vec<WindowInfo> {
        let mut windows: Vec<WindowInfo> = Vec::new();
        unsafe {
            EnumWindows(
                Some(window_enum_proc),
                (&mut windows as *mut Vec<WindowInfo>) as LPARAM,
            );
        }
        windows
    }

    pub fn get_cursor_pos() -> Option<(i32, i32)> {
        let mut pt = POINT { x: 0, y: 0 };
        unsafe {
            if GetCursorPos(&mut pt) != 0 {
                Some((pt.x, pt.y))
            } else {
                None
            }
        }
    }

    pub fn virtual_screen_rect() -> CaptureRect {
        unsafe {
            CaptureRect {
                x: GetSystemMetrics(SM_XVIRTUALSCREEN),
                y: GetSystemMetrics(SM_YVIRTUALSCREEN),
                width: GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1) as u32,
                height: GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1) as u32,
            }
        }
    }

    pub fn capture_region(rect: CaptureRect) -> Result<CapturedFrame, CaptureError> {
        if rect.width == 0 || rect.height == 0 || rect.width > 16384 || rect.height > 16384 {
            return Err(CaptureError::InvalidRegion(format!(
                "invalid dimensions {}x{}",
                rect.width, rect.height
            )));
        }

        unsafe {
            let screen_dc = GetDC(std::ptr::null_mut());
            if screen_dc.is_null() {
                return Err(CaptureError::PlatformError("GetDC(NULL) failed".into()));
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_null() {
                ReleaseDC(std::ptr::null_mut(), screen_dc);
                return Err(CaptureError::PlatformError(
                    "CreateCompatibleDC failed".into(),
                ));
            }
            let bitmap = CreateCompatibleBitmap(screen_dc, rect.width as i32, rect.height as i32);
            if bitmap.is_null() {
                DeleteDC(mem_dc);
                ReleaseDC(std::ptr::null_mut(), screen_dc);
                return Err(CaptureError::PlatformError(
                    "CreateCompatibleBitmap failed".into(),
                ));
            }

            let old_obj = SelectObject(mem_dc, bitmap);
            let blt_ok = BitBlt(
                mem_dc,
                0,
                0,
                rect.width as i32,
                rect.height as i32,
                screen_dc,
                rect.x,
                rect.y,
                SRCCOPY,
            );

            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = rect.width as i32;
            bmi.bmiHeader.biHeight = -(rect.height as i32);
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB;

            let pixel_bytes = (rect.width as usize) * (rect.height as usize) * 4;
            let mut bgra = vec![0u8; pixel_bytes];

            let lines = if blt_ok != 0 {
                GetDIBits(
                    mem_dc,
                    bitmap,
                    0,
                    rect.height,
                    bgra.as_mut_ptr() as *mut _,
                    &mut bmi,
                    DIB_RGB_COLORS,
                )
            } else {
                0
            };

            SelectObject(mem_dc, old_obj);
            DeleteObject(bitmap);
            DeleteDC(mem_dc);
            ReleaseDC(std::ptr::null_mut(), screen_dc);

            if blt_ok == 0 || lines == 0 {
                return Err(CaptureError::PlatformError(
                    "BitBlt/GetDIBits failed to read desktop framebuffer".into(),
                ));
            }

            for chunk in bgra.chunks_exact_mut(4) {
                chunk.swap(0, 2);
                chunk[3] = 255;
            }

            Ok(CapturedFrame {
                origin_x: rect.x,
                origin_y: rect.y,
                width: rect.width,
                height: rect.height,
                rgba: bgra,
            })
        }
    }
}

#[cfg(not(windows))]
mod win_impl {
    use super::*;

    pub fn list_monitors() -> Vec<MonitorInfo> {
        Vec::new()
    }

    pub fn list_visible_windows() -> Vec<WindowInfo> {
        Vec::new()
    }

    pub fn list_own_window_rects() -> Vec<CaptureRect> {
        Vec::new()
    }

    pub fn get_cursor_pos() -> Option<(i32, i32)> {
        None
    }

    pub fn virtual_screen_rect() -> CaptureRect {
        CaptureRect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        }
    }

    pub fn capture_region(_rect: CaptureRect) -> Result<CapturedFrame, CaptureError> {
        Err(CaptureError::UnsupportedPlatform)
    }
}

pub fn list_monitors() -> Vec<MonitorInfo> {
    win_impl::list_monitors()
}

pub fn list_visible_windows() -> Vec<WindowInfo> {
    win_impl::list_visible_windows()
}

pub fn list_own_window_rects() -> Vec<CaptureRect> {
    win_impl::list_own_window_rects()
}

pub fn get_cursor_pos() -> Option<(i32, i32)> {
    win_impl::get_cursor_pos()
}

pub fn capture_region(rect: CaptureRect) -> Result<CapturedFrame, CaptureError> {
    win_impl::capture_region(rect)
}

pub fn capture_monitor(monitor_index: usize) -> Result<CapturedFrame, CaptureError> {
    let monitors = list_monitors();
    let target = monitors
        .get(monitor_index)
        .or_else(|| monitors.first())
        .ok_or_else(|| CaptureError::PlatformError("no display monitors found".into()))?;
    capture_region(target.rect)
}

pub fn capture_virtual_screen() -> Result<CapturedFrame, CaptureError> {
    capture_region(win_impl::virtual_screen_rect())
}
