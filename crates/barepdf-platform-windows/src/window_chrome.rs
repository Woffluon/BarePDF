use raw_window_handle::{RawWindowHandle, WindowHandle};
use std::ffi::c_void;
use std::marker::PhantomData;
use std::mem::size_of;
use windows::core::{IUnknown, IUnknown_Vtbl, Interface, GUID, HRESULT};
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
};
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DONOTROUND, DWMWCP_ROUND, DWM_WINDOW_CORNER_PREFERENCE,
};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, InvalidateRgn, MonitorFromPoint, MonitorFromRect, MonitorFromWindow, HMONITOR,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITOR_DEFAULTTOPRIMARY,
};
use windows_sys::Win32::UI::Controls::MARGINS;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetWindowLongPtrW, GetWindowPlacement, IsIconic, IsZoomed, PostMessageW, SendMessageW,
    SetWindowLongPtrW, SetWindowPlacement, SetWindowPos, ShowWindow, GWL_STYLE, HTBOTTOM,
    HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT,
    HWND_TOP, SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED,
    SW_SHOWNORMAL, WINDOWPLACEMENT, WM_CLOSE, WM_LBUTTONUP, WM_NCLBUTTONDOWN,
    WPF_RESTORETOMAXIMIZED, WS_MAXIMIZE,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowHit {
    Caption,
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowCommand {
    Minimize,
    Maximize,
    ToggleMaximize,
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowPlacementState {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
    pub minimized: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WorkAreaBounds {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MonitorBounds {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

fn rect_dimensions(rect: RECT) -> Option<(i32, i32)> {
    let width = rect.right.checked_sub(rect.left)?;
    let height = rect.bottom.checked_sub(rect.top)?;
    (width > 0 && height > 0).then_some((width, height))
}

fn monitor_bounds_from_rect(rect: RECT) -> Option<MonitorBounds> {
    let (width, height) = rect_dimensions(rect)?;
    Some(MonitorBounds {
        x: rect.left,
        y: rect.top,
        width,
        height,
    })
}

fn clear_maximize_style(style: isize) -> Option<isize> {
    if style == 0 {
        return None;
    }
    let updated = style & !(WS_MAXIMIZE as isize);
    (updated != style).then_some(updated)
}

const CLSID_TASKBAR_LIST: GUID = GUID::from_u128(0x56fdf344_fd6d_11d0_958a_006097c9a090);

#[repr(C)]
#[allow(non_snake_case, dead_code)]
struct ITaskbarListVtbl {
    base: IUnknown_Vtbl,
    HrInit: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    AddTab: unsafe extern "system" fn(*mut c_void, HWND) -> HRESULT,
    DeleteTab: unsafe extern "system" fn(*mut c_void, HWND) -> HRESULT,
    ActivateTab: unsafe extern "system" fn(*mut c_void, HWND) -> HRESULT,
    SetActiveAlt: unsafe extern "system" fn(*mut c_void, HWND) -> HRESULT,
}

#[repr(C)]
#[allow(non_snake_case)]
struct ITaskbarList2Vtbl {
    base: ITaskbarListVtbl,
    MarkFullscreenWindow: unsafe extern "system" fn(*mut c_void, HWND, i32) -> HRESULT,
}

#[repr(transparent)]
#[derive(Clone)]
struct TaskbarList2(IUnknown);

// SAFETY: `TaskbarList2` is `#[repr(transparent)]` over `windows::core::IUnknown`, its `IID`
// matches the documented Windows `ITaskbarList2` interface (`602d4995-b13a-429b-a66e-1935e44f4317`),
// and `ITaskbarList2Vtbl` matches the exact COM vtable layout (`IUnknown` + `ITaskbarList` +
// `MarkFullscreenWindow`).
unsafe impl Interface for TaskbarList2 {
    type Vtable = ITaskbarList2Vtbl;
    const IID: GUID = GUID::from_u128(0x602d4995_b13a_429b_a66e_1935e44f4317);
}

struct ComApartmentGuard {
    uninitialize: bool,
    _not_send_or_sync: PhantomData<*mut ()>,
}

impl ComApartmentGuard {
    fn initialize() -> Option<Self> {
        // SAFETY: Null reserved pointer is required by `CoInitializeEx`. When initialization
        // succeeds (`S_OK` or `S_FALSE`), `Drop` balances it with one `CoUninitialize` call on the
        // same thread. `RPC_E_CHANGED_MODE` indicates COM is already initialized on this thread
        // with another concurrency model and must not be uninitialized by this guard.
        let result = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if result.is_ok() {
            Some(Self {
                uninitialize: true,
                _not_send_or_sync: PhantomData,
            })
        } else if result == RPC_E_CHANGED_MODE {
            Some(Self {
                uninitialize: false,
                _not_send_or_sync: PhantomData,
            })
        } else {
            None
        }
    }
}

impl Drop for ComApartmentGuard {
    fn drop(&mut self) {
        if self.uninitialize {
            // SAFETY: This guard recorded one successful `CoInitializeEx` call on the current
            // thread and is `!Send`/`!Sync`, so `CoUninitialize` runs on the same thread after
            // all COM interfaces created within the scope have already been dropped.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn mark_taskbar_fullscreen(hwnd: HWND, fullscreen: bool) -> bool {
    let Some(_apartment) = ComApartmentGuard::initialize() else {
        return false;
    };
    // SAFETY: COM is initialized on the calling thread via `_apartment`. `CLSID_TASKBAR_LIST` and
    // `TaskbarList2::IID` are the documented in-process Shell taskbar list identifiers with no
    // outer aggregate (`None`). `_apartment` outlives `taskbar` due to reverse drop order.
    let Ok(taskbar) =
        (unsafe { CoCreateInstance::<_, TaskbarList2>(&CLSID_TASKBAR_LIST, None, CLSCTX_ALL) })
    else {
        return false;
    };
    let vtable = Interface::vtable(&taskbar);
    let raw = Interface::as_raw(&taskbar);
    // SAFETY: `taskbar` is a live `ITaskbarList2` COM pointer initialized by `CoCreateInstance`.
    // `HrInit` must succeed before calling `ITaskbarList2` methods.
    if unsafe { (vtable.base.HrInit)(raw) }.is_err() {
        return false;
    }
    // SAFETY: `taskbar` is an initialized `ITaskbarList2` COM pointer and `hwnd` is a live
    // Win32 window handle; `MarkFullscreenWindow` takes `(HWND, BOOL)` by value.
    unsafe { (vtable.MarkFullscreenWindow)(raw, hwnd, i32::from(fullscreen)) }.is_ok()
}

fn set_window_corner_preference(hwnd: HWND, preference: DWM_WINDOW_CORNER_PREFERENCE) -> i32 {
    // SAFETY: `hwnd` is a live Win32 window handle and `preference` is a stack-allocated
    // `DWM_WINDOW_CORNER_PREFERENCE` whose exact byte size is passed to `DwmSetWindowAttribute`.
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            (&raw const preference).cast(),
            u32::try_from(size_of::<DWM_WINDOW_CORNER_PREFERENCE>()).unwrap_or(4),
        )
    }
}

fn clamp_rect_to_work_area(
    x: Option<i32>,
    y: Option<i32>,
    width: u32,
    height: u32,
    work_area: WorkAreaBounds,
) -> (i32, i32, i32, i32) {
    let work_w = work_area.right.saturating_sub(work_area.left).max(1);
    let work_h = work_area.bottom.saturating_sub(work_area.top).max(1);
    let clamped_w = i32::try_from(width).unwrap_or(i32::MAX).max(1).min(work_w);
    let clamped_h = i32::try_from(height).unwrap_or(i32::MAX).max(1).min(work_h);

    let max_x = work_area
        .right
        .saturating_sub(clamped_w)
        .max(work_area.left);
    let max_y = work_area
        .bottom
        .saturating_sub(clamped_h)
        .max(work_area.top);

    let clamped_x = match x {
        Some(pos_x) => pos_x.clamp(work_area.left, max_x),
        None => work_area.left.saturating_add((work_w - clamped_w) / 2),
    };
    let clamped_y = match y {
        Some(pos_y) => pos_y.clamp(work_area.top, max_y),
        None => work_area.top.saturating_add((work_h - clamped_h) / 2),
    };

    (clamped_x, clamped_y, clamped_w, clamped_h)
}

fn query_monitor_info(monitor: HMONITOR) -> Option<MONITORINFO> {
    if monitor.is_null() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: u32::try_from(size_of::<MONITORINFO>()).ok()?,
        rcMonitor: RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        rcWork: RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        dwFlags: 0,
    };
    // SAFETY: `monitor` is a non-null `HMONITOR` returned by a Win32 monitor lookup function, and
    // `info` is a stack-allocated `MONITORINFO` with `cbSize` initialized to its exact byte size.
    let ok = unsafe { GetMonitorInfoW(monitor, &raw mut info) };
    (ok != 0).then_some(info)
}

fn monitor_work_offset(monitor: HMONITOR) -> (i32, i32) {
    query_monitor_info(monitor).map_or((0, 0), |info| {
        (
            info.rcWork.left.saturating_sub(info.rcMonitor.left),
            info.rcWork.top.saturating_sub(info.rcMonitor.top),
        )
    })
}

impl WindowHit {
    #[must_use]
    pub const fn hit_test_code(self) -> usize {
        hit_test_code(self)
    }

    #[must_use]
    pub const fn from_resize_edge(edge: i32) -> Option<Self> {
        from_resize_edge(edge)
    }
}

#[must_use]
pub const fn hit_test_code(hit: WindowHit) -> usize {
    match hit {
        WindowHit::Caption => HTCAPTION as usize,
        WindowHit::Left => HTLEFT as usize,
        WindowHit::Right => HTRIGHT as usize,
        WindowHit::Top => HTTOP as usize,
        WindowHit::Bottom => HTBOTTOM as usize,
        WindowHit::TopLeft => HTTOPLEFT as usize,
        WindowHit::TopRight => HTTOPRIGHT as usize,
        WindowHit::BottomLeft => HTBOTTOMLEFT as usize,
        WindowHit::BottomRight => HTBOTTOMRIGHT as usize,
    }
}

#[must_use]
pub const fn from_resize_edge(edge: i32) -> Option<WindowHit> {
    match edge {
        0 => Some(WindowHit::Left),
        1 => Some(WindowHit::Right),
        2 => Some(WindowHit::Top),
        3 => Some(WindowHit::Bottom),
        4 => Some(WindowHit::TopLeft),
        5 => Some(WindowHit::TopRight),
        6 => Some(WindowHit::BottomLeft),
        7 => Some(WindowHit::BottomRight),
        _ => None,
    }
}

fn win32_hwnd(window: WindowHandle<'_>) -> Option<HWND> {
    if let RawWindowHandle::Win32(handle) = window.as_raw() {
        let hwnd = handle.hwnd.get() as HWND;
        (!hwnd.is_null()).then_some(hwnd)
    } else {
        None
    }
}

#[must_use]
pub fn begin_native_drag(window: WindowHandle<'_>, hit: WindowHit) -> bool {
    let Some(hwnd) = win32_hwnd(window) else {
        return false;
    };
    // SAFETY: `ReleaseCapture` has no pointer preconditions and releases any mouse capture on the
    // current UI thread before handing control to the native window manager move/resize loop.
    unsafe {
        ReleaseCapture();
    }
    // SAFETY: `window` guarantees a live Win32 `HWND` on the calling thread. `WM_NCLBUTTONDOWN`
    // takes the hit-test code in `WPARAM` and `0` in `LPARAM` with no pointer dereferences.
    // Following the synchronous modal move loop, post `WM_LBUTTONUP` so any listening UI frameworks
    // release their mouse capture.
    unsafe {
        SendMessageW(hwnd, WM_NCLBUTTONDOWN, hit_test_code(hit), 0);
        PostMessageW(hwnd, WM_LBUTTONUP, 0, 0);
    }
    true
}

#[must_use]
pub fn send_window_command(window: WindowHandle<'_>, command: WindowCommand) -> bool {
    let Some(hwnd) = win32_hwnd(window) else {
        return false;
    };
    match command {
        WindowCommand::Minimize => {
            // SAFETY: `window` guarantees a live Win32 `HWND` on the calling UI thread.
            unsafe {
                ShowWindow(hwnd, SW_MINIMIZE);
            }
            true
        }
        WindowCommand::Maximize => {
            // SAFETY: `window` guarantees a live Win32 `HWND` on the calling UI thread.
            unsafe {
                ShowWindow(hwnd, SW_MAXIMIZE);
            }
            true
        }
        WindowCommand::ToggleMaximize => {
            let cmd = if is_window_maximized(window) {
                SW_RESTORE
            } else {
                SW_MAXIMIZE
            };
            // SAFETY: `window` guarantees a live Win32 `HWND` on the calling UI thread.
            unsafe {
                ShowWindow(hwnd, cmd);
            }
            true
        }
        WindowCommand::Close => {
            // SAFETY: `window` guarantees a live Win32 `HWND`. `PostMessageW` enqueues `WM_CLOSE`
            // asynchronously without dereferencing any pointers.
            unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) != 0 }
        }
    }
}

#[must_use]
pub fn apply_frameless_style(window: WindowHandle<'_>) -> bool {
    let Some(hwnd) = win32_hwnd(window) else {
        return false;
    };
    let corner_hr = set_window_corner_preference(hwnd, DWMWCP_ROUND);
    let margins = MARGINS {
        cxLeftWidth: 1,
        cxRightWidth: 1,
        cyTopHeight: 1,
        cyBottomHeight: 1,
    };
    // SAFETY: `hwnd` is a live Win32 window handle and `margins` is a valid stack-allocated
    // `MARGINS` struct that lives for the duration of the synchronous call.
    let frame_hr = unsafe { DwmExtendFrameIntoClientArea(hwnd, &raw const margins) };
    corner_hr >= 0 && frame_hr >= 0
}

/// Adjusts Win32 bounds, maximize style, DWM corner preference, and taskbar fullscreen state when
/// entering or exiting fullscreen on a frameless window.
///
/// Returns `false` for non-Win32 handles, unavailable monitor bounds, or failed Win32 positioning.
#[must_use]
pub fn set_fullscreen_window_bounds(
    window: WindowHandle<'_>,
    fullscreen: bool,
    restore_maximized: bool,
) -> bool {
    let Some(hwnd) = win32_hwnd(window) else {
        return false;
    };

    if fullscreen {
        // SAFETY: `window` guarantees a live Win32 `HWND`; `MonitorFromWindow` reads window
        // bounds without dereferencing user pointers.
        let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        let Some(info) = query_monitor_info(monitor) else {
            return false;
        };
        let Some(bounds) = monitor_bounds_from_rect(info.rcMonitor) else {
            return false;
        };

        // SAFETY: `window` guarantees a live Win32 `HWND`. `IsZoomed` inspects window state
        // without dereferencing user pointers.
        if unsafe { IsZoomed(hwnd) != 0 } {
            // SAFETY: `window` guarantees a live Win32 `HWND` on its owner thread; reading
            // `GWL_STYLE` performs no pointer dereferences.
            let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) };
            if let Some(cleared_style) = clear_maximize_style(style) {
                // SAFETY: `window` guarantees a live Win32 `HWND` on its owner thread; clearing
                // `WS_MAXIMIZE` avoids `WM_NCCALCSIZE` work-area clamping and takes effect on the
                // `SetWindowPos` call below with `SWP_FRAMECHANGED`.
                unsafe {
                    SetWindowLongPtrW(hwnd, GWL_STYLE, cleared_style);
                }
            }
        }

        let _ = set_window_corner_preference(hwnd, DWMWCP_DONOTROUND);
        let _ = mark_taskbar_fullscreen(hwnd, true);

        // SAFETY: `window` guarantees a live Win32 `HWND` on its owner thread, and `bounds` holds
        // validated positive monitor coordinates from `GetMonitorInfoW`.
        let positioned = unsafe {
            SetWindowPos(
                hwnd,
                HWND_TOP,
                bounds.x,
                bounds.y,
                bounds.width,
                bounds.height,
                SWP_FRAMECHANGED | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
            ) != 0
        };
        if !positioned {
            return false;
        }

        // SAFETY: `window` guarantees a live Win32 `HWND`; passing a null `HRGN` invalidates the
        // entire client region for repaint without erasing the background.
        unsafe {
            InvalidateRgn(hwnd, std::ptr::null_mut(), 0);
        }
        true
    } else {
        let _ = set_window_corner_preference(hwnd, DWMWCP_ROUND);
        let _ = mark_taskbar_fullscreen(hwnd, false);

        if restore_maximized {
            // SAFETY: `window` guarantees a live Win32 `HWND` on the calling UI thread.
            unsafe {
                ShowWindow(hwnd, SW_MAXIMIZE);
            }
        } else {
            // SAFETY: `window` guarantees a live Win32 `HWND`. `IsZoomed` inspects window state
            // without dereferencing user pointers.
            if unsafe { IsZoomed(hwnd) != 0 } {
                // SAFETY: `window` guarantees a live Win32 `HWND` on the calling UI thread.
                unsafe {
                    ShowWindow(hwnd, SW_RESTORE);
                }
            }
        }

        // SAFETY: `window` guarantees a live Win32 `HWND` on its owner thread; `SWP_NOMOVE`,
        // `SWP_NOSIZE`, and `SWP_NOZORDER` preserve existing placement while recalculating the
        // non-client frame via `SWP_FRAMECHANGED`.
        let updated = unsafe {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
            ) != 0
        };
        if !updated {
            return false;
        }

        // SAFETY: `window` guarantees a live Win32 `HWND`; passing a null `HRGN` invalidates the
        // entire client region for repaint without erasing the background.
        unsafe {
            InvalidateRgn(hwnd, std::ptr::null_mut(), 0);
        }
        true
    }
}

#[must_use]
pub fn is_window_maximized(window: WindowHandle<'_>) -> bool {
    let Some(hwnd) = win32_hwnd(window) else {
        return false;
    };
    // SAFETY: `window` guarantees a live Win32 `HWND`. `IsZoomed` inspects window state without
    // dereferencing user pointers.
    unsafe { IsZoomed(hwnd) != 0 }
}

#[must_use]
pub fn is_window_minimized(window: WindowHandle<'_>) -> bool {
    let Some(hwnd) = win32_hwnd(window) else {
        return false;
    };
    // SAFETY: `window` guarantees a live Win32 `HWND`. `IsIconic` inspects window state without
    // dereferencing user pointers.
    unsafe { IsIconic(hwnd) != 0 }
}

#[must_use]
pub fn capture_window_placement(window: WindowHandle<'_>) -> Option<WindowPlacementState> {
    let hwnd = win32_hwnd(window)?;
    let mut placement = WINDOWPLACEMENT {
        length: u32::try_from(size_of::<WINDOWPLACEMENT>()).ok()?,
        flags: 0,
        showCmd: 0,
        ptMinPosition: POINT { x: 0, y: 0 },
        ptMaxPosition: POINT { x: 0, y: 0 },
        rcNormalPosition: RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
    };
    // SAFETY: `window` guarantees a live Win32 `HWND`, and `placement` is a valid stack-allocated
    // `WINDOWPLACEMENT` with `length` initialized to its exact byte size.
    if unsafe { GetWindowPlacement(hwnd, &raw mut placement) } == 0 {
        return None;
    }
    // SAFETY: `window` guarantees a live Win32 `HWND`; `MonitorFromWindow` reads window bounds
    // without dereferencing user pointers.
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let (work_offset_x, work_offset_y) = monitor_work_offset(monitor);

    // SAFETY: `window` guarantees a live Win32 `HWND`. `IsIconic` inspects window state without
    // dereferencing user pointers.
    let iconic = unsafe { IsIconic(hwnd) != 0 };
    let minimized = placement.showCmd == SW_SHOWMINIMIZED as u32 || iconic;
    // SAFETY: `window` guarantees a live Win32 `HWND`. `IsZoomed` inspects window state without
    // dereferencing user pointers.
    let zoomed = unsafe { IsZoomed(hwnd) != 0 };
    let maximized = placement.showCmd == SW_SHOWMAXIMIZED as u32
        || (minimized && (placement.flags & WPF_RESTORETOMAXIMIZED) != 0)
        || (!minimized && zoomed);

    let rc = placement.rcNormalPosition;
    let x = rc.left.saturating_add(work_offset_x);
    let y = rc.top.saturating_add(work_offset_y);
    let width = u32::try_from(rc.right.saturating_sub(rc.left).max(0)).unwrap_or(0);
    let height = u32::try_from(rc.bottom.saturating_sub(rc.top).max(0)).unwrap_or(0);

    Some(WindowPlacementState {
        x,
        y,
        width,
        height,
        maximized,
        minimized,
    })
}

#[must_use]
pub fn apply_window_placement(
    window: WindowHandle<'_>,
    x: Option<i32>,
    y: Option<i32>,
    width: u32,
    height: u32,
    maximized: bool,
) -> bool {
    let Some(hwnd) = win32_hwnd(window) else {
        return false;
    };
    let probe_w = i32::try_from(width).unwrap_or(i32::MAX).max(1);
    let probe_h = i32::try_from(height).unwrap_or(i32::MAX).max(1);

    let target_monitor = if let (Some(px), Some(py)) = (x, y) {
        let probe = RECT {
            left: px,
            top: py,
            right: px.saturating_add(probe_w),
            bottom: py.saturating_add(probe_h),
        };
        // SAFETY: `probe` is a valid stack-allocated `RECT` passed to `MonitorFromRect` for
        // synchronous read-only monitor intersection lookup.
        let hit = unsafe { MonitorFromRect(&raw const probe, MONITOR_DEFAULTTONULL) };
        if hit.is_null() {
            // SAFETY: `MonitorFromPoint` takes a `POINT` by value and selects the primary monitor.
            unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) }
        } else {
            hit
        }
    } else {
        // SAFETY: `MonitorFromPoint` takes a `POINT` by value and selects the primary monitor.
        unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) }
    };

    let Some(info) = query_monitor_info(target_monitor) else {
        return false;
    };
    let work = WorkAreaBounds {
        left: info.rcWork.left,
        top: info.rcWork.top,
        right: info.rcWork.right,
        bottom: info.rcWork.bottom,
    };
    let (clamped_x, clamped_y, clamped_w, clamped_h) =
        clamp_rect_to_work_area(x, y, width, height, work);
    let work_offset_x = info.rcWork.left.saturating_sub(info.rcMonitor.left);
    let work_offset_y = info.rcWork.top.saturating_sub(info.rcMonitor.top);
    let wp_x = clamped_x.saturating_sub(work_offset_x);
    let wp_y = clamped_y.saturating_sub(work_offset_y);

    let Ok(length) = u32::try_from(size_of::<WINDOWPLACEMENT>()) else {
        return false;
    };
    let placement = WINDOWPLACEMENT {
        length,
        flags: 0,
        showCmd: if maximized {
            SW_SHOWMAXIMIZED as u32
        } else {
            SW_SHOWNORMAL as u32
        },
        ptMinPosition: POINT { x: 0, y: 0 },
        ptMaxPosition: POINT { x: 0, y: 0 },
        rcNormalPosition: RECT {
            left: wp_x,
            top: wp_y,
            right: wp_x.saturating_add(clamped_w),
            bottom: wp_y.saturating_add(clamped_h),
        },
    };
    // SAFETY: `window` guarantees a live Win32 `HWND`, and `placement` is a valid stack-allocated
    // `WINDOWPLACEMENT` with `length` initialized to its exact byte size.
    unsafe { SetWindowPlacement(hwnd, &raw const placement) != 0 }
}

#[cfg(test)]
mod tests {
    use super::{
        apply_frameless_style, apply_window_placement, begin_native_drag, capture_window_placement,
        clamp_rect_to_work_area, clear_maximize_style, from_resize_edge, hit_test_code,
        is_window_maximized, is_window_minimized, monitor_bounds_from_rect, rect_dimensions,
        send_window_command, set_fullscreen_window_bounds, ComApartmentGuard, MonitorBounds,
        WindowCommand, WindowHit, WorkAreaBounds,
    };
    use raw_window_handle::{RawWindowHandle, WebWindowHandle, WindowHandle};
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT,
        HTTOPRIGHT, WS_CLIPSIBLINGS, WS_MAXIMIZE, WS_POPUP, WS_VISIBLE,
    };

    #[test]
    fn hit_test_code_maps_all_window_hit_variants_to_win32_constants() {
        assert_eq!(hit_test_code(WindowHit::Caption), HTCAPTION as usize);
        assert_eq!(hit_test_code(WindowHit::Left), HTLEFT as usize);
        assert_eq!(hit_test_code(WindowHit::Right), HTRIGHT as usize);
        assert_eq!(hit_test_code(WindowHit::Top), HTTOP as usize);
        assert_eq!(hit_test_code(WindowHit::Bottom), HTBOTTOM as usize);
        assert_eq!(hit_test_code(WindowHit::TopLeft), HTTOPLEFT as usize);
        assert_eq!(hit_test_code(WindowHit::TopRight), HTTOPRIGHT as usize);
        assert_eq!(hit_test_code(WindowHit::BottomLeft), HTBOTTOMLEFT as usize);
        assert_eq!(
            hit_test_code(WindowHit::BottomRight),
            HTBOTTOMRIGHT as usize
        );
        assert_eq!(WindowHit::Caption.hit_test_code(), HTCAPTION as usize);
    }

    #[test]
    fn from_resize_edge_maps_valid_edges_and_rejects_out_of_range() {
        assert_eq!(from_resize_edge(-1), None);
        assert_eq!(from_resize_edge(0), Some(WindowHit::Left));
        assert_eq!(from_resize_edge(1), Some(WindowHit::Right));
        assert_eq!(from_resize_edge(2), Some(WindowHit::Top));
        assert_eq!(from_resize_edge(3), Some(WindowHit::Bottom));
        assert_eq!(from_resize_edge(4), Some(WindowHit::TopLeft));
        assert_eq!(from_resize_edge(5), Some(WindowHit::TopRight));
        assert_eq!(from_resize_edge(6), Some(WindowHit::BottomLeft));
        assert_eq!(from_resize_edge(7), Some(WindowHit::BottomRight));
        assert_eq!(from_resize_edge(8), None);
        assert_eq!(WindowHit::from_resize_edge(0), Some(WindowHit::Left));
        assert_eq!(WindowHit::from_resize_edge(99), None);
    }

    #[test]
    fn non_win32_window_handles_return_false_gracefully() {
        let raw = RawWindowHandle::Web(WebWindowHandle::new(1));
        // SAFETY: `WebWindowHandle` carries an inert integer ID and is never dereferenced by our
        // Win32 window chrome functions.
        let handle = unsafe { WindowHandle::borrow_raw(raw) };

        assert!(!begin_native_drag(handle, WindowHit::Caption));
        assert!(!send_window_command(handle, WindowCommand::Minimize));
        assert!(!send_window_command(handle, WindowCommand::Maximize));
        assert!(!send_window_command(handle, WindowCommand::ToggleMaximize));
        assert!(!send_window_command(handle, WindowCommand::Close));
        assert!(!apply_frameless_style(handle));
        assert!(!is_window_maximized(handle));
        assert!(!is_window_minimized(handle));
        assert_eq!(capture_window_placement(handle), None);
        assert!(!apply_window_placement(
            handle,
            Some(100),
            Some(100),
            1040,
            720,
            false,
        ));
        assert!(!set_fullscreen_window_bounds(handle, true, false));
        assert!(!set_fullscreen_window_bounds(handle, true, true));
        assert!(!set_fullscreen_window_bounds(handle, false, false));
        assert!(!set_fullscreen_window_bounds(handle, false, true));
    }

    #[test]
    fn rect_dimensions_computes_positive_extents_and_rejects_invalid_rects() {
        assert_eq!(
            rect_dimensions(RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }),
            Some((1920, 1080))
        );
        assert_eq!(
            rect_dimensions(RECT {
                left: -2560,
                top: -360,
                right: 0,
                bottom: 1080,
            }),
            Some((2560, 1440))
        );
        assert_eq!(
            rect_dimensions(RECT {
                left: 100,
                top: 0,
                right: 100,
                bottom: 1080,
            }),
            None
        );
        assert_eq!(
            rect_dimensions(RECT {
                left: 0,
                top: 50,
                right: 1920,
                bottom: 50,
            }),
            None
        );
        assert_eq!(
            rect_dimensions(RECT {
                left: 500,
                top: 500,
                right: 400,
                bottom: 600,
            }),
            None
        );
        assert_eq!(
            rect_dimensions(RECT {
                left: i32::MIN,
                top: 0,
                right: 1,
                bottom: 100,
            }),
            None
        );
    }

    #[test]
    fn monitor_bounds_from_rect_preserves_monitor_origin_and_size() {
        assert_eq!(
            monitor_bounds_from_rect(RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }),
            Some(MonitorBounds {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            })
        );
        assert_eq!(
            monitor_bounds_from_rect(RECT {
                left: -1920,
                top: 0,
                right: 0,
                bottom: 1080,
            }),
            Some(MonitorBounds {
                x: -1920,
                y: 0,
                width: 1920,
                height: 1080,
            })
        );
        assert_eq!(
            monitor_bounds_from_rect(RECT {
                left: 1920,
                top: -240,
                right: 5760,
                bottom: 1920,
            }),
            Some(MonitorBounds {
                x: 1920,
                y: -240,
                width: 3840,
                height: 2160,
            })
        );
        assert_eq!(
            monitor_bounds_from_rect(RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            }),
            None
        );
    }

    #[test]
    fn clear_maximize_style_strips_only_ws_maximize_bit() {
        assert_eq!(clear_maximize_style(0), None);

        let non_maximized = (WS_VISIBLE | WS_CLIPSIBLINGS) as isize;
        assert_eq!(clear_maximize_style(non_maximized), None);

        let maximized = (WS_VISIBLE | WS_CLIPSIBLINGS | WS_MAXIMIZE) as isize;
        assert_eq!(clear_maximize_style(maximized), Some(non_maximized));

        let sign_extended_without_max = i64::from((WS_POPUP | WS_VISIBLE) as i32) as isize;
        let sign_extended_with_max =
            i64::from((WS_POPUP | WS_VISIBLE | WS_MAXIMIZE) as i32) as isize;
        assert_eq!(
            clear_maximize_style(sign_extended_with_max),
            Some(sign_extended_without_max)
        );
    }

    #[test]
    fn com_apartment_guard_initializes_and_nests_cleanly() {
        let first = ComApartmentGuard::initialize().expect("STA COM init should succeed");
        let second = ComApartmentGuard::initialize().expect("nested COM init should succeed");
        drop(second);
        drop(first);
    }

    #[test]
    fn clamp_rect_to_work_area_centers_and_clamps_across_monitor_edges() {
        let primary = WorkAreaBounds {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };

        // Missing coordinates center inside the work area.
        assert_eq!(
            clamp_rect_to_work_area(None, None, 1100, 800, primary),
            (410, 120, 1100, 800)
        );

        // In-bounds position is preserved verbatim.
        assert_eq!(
            clamp_rect_to_work_area(Some(160), Some(120), 1040, 720, primary),
            (160, 120, 1040, 720)
        );

        // Overflowing bottom-right edge (221215 symptom) clamps inside work area.
        assert_eq!(
            clamp_rect_to_work_area(Some(1400), Some(700), 1040, 720, primary),
            (880, 320, 1040, 720)
        );

        // Off-screen negative coordinates clamp cleanly into primary origin.
        assert_eq!(
            clamp_rect_to_work_area(Some(-2400), Some(-500), 1040, 720, primary),
            (0, 0, 1040, 720)
        );

        // Oversized dimensions clamp to work area bounds, zero dimensions clamp to 1px.
        assert_eq!(
            clamp_rect_to_work_area(Some(50), Some(50), 3000, 2000, primary),
            (0, 0, 1920, 1040)
        );
        assert_eq!(
            clamp_rect_to_work_area(Some(50), Some(50), 0, 0, primary),
            (50, 50, 1, 1)
        );

        // Secondary monitor with negative coordinates and top taskbar offset.
        let left_monitor = WorkAreaBounds {
            left: -1920,
            top: 48,
            right: 0,
            bottom: 1080,
        };
        assert_eq!(
            clamp_rect_to_work_area(Some(-1600), Some(20), 1000, 700, left_monitor),
            (-1600, 48, 1000, 700)
        );
        assert_eq!(
            clamp_rect_to_work_area(Some(-500), Some(500), 1000, 700, left_monitor),
            (-1000, 380, 1000, 700)
        );
    }
}
