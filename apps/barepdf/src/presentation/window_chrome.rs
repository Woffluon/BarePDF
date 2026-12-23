use super::state::AppState;
#[cfg(windows)]
use crate::infrastructure::platform::{
    apply_frameless_style, apply_window_placement, capture_window_placement, is_window_maximized,
    is_window_minimized, send_window_command, set_fullscreen_window_bounds, WindowCommand,
};
use barepdf_core::UserPreferences;
use barepdf_ui::AppWindow;
use i_slint_backend_winit::WinitWindowAccessor;
#[cfg(windows)]
use raw_window_handle::HasWindowHandle;
#[cfg(not(windows))]
use slint::{ComponentHandle, LogicalSize, PhysicalPosition};
#[cfg(windows)]
use slint::{ComponentHandle, LogicalSize, PhysicalPosition, PhysicalSize, Timer};
#[cfg(windows)]
use std::time::Duration;

#[cfg(windows)]
pub(crate) fn is_maximized(window: &AppWindow) -> bool {
    let window_handle = window.window().window_handle();
    if let Ok(handle) = window_handle.window_handle() {
        is_window_maximized(handle)
    } else {
        false
    }
}

#[cfg(not(windows))]
pub(crate) fn is_maximized(window: &AppWindow) -> bool {
    window
        .window()
        .with_winit_window(|w| w.is_maximized())
        .unwrap_or(false)
}

#[cfg(windows)]
pub(crate) fn is_minimized(window: &AppWindow) -> bool {
    let window_handle = window.window().window_handle();
    if let Ok(handle) = window_handle.window_handle() {
        is_window_minimized(handle)
    } else {
        false
    }
}

#[cfg(not(windows))]
pub(crate) fn is_minimized(window: &AppWindow) -> bool {
    window
        .window()
        .with_winit_window(|w| w.is_minimized().unwrap_or(false))
        .unwrap_or(false)
}

#[allow(clippy::cast_precision_loss)] // Window dimensions are small UI extents.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // Values are clamped to positive minimums before casting.
fn physical_to_logical_extent(physical: u32, scale: f32, minimum: u32) -> u32 {
    ((physical as f32) / scale.max(0.1))
        .round()
        .max(minimum as f32) as u32
}

#[cfg(windows)]
#[allow(clippy::cast_precision_loss)] // Window dimensions are small UI extents.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // Clamped positive product fits in u32.
fn logical_to_physical_extent(logical: u32, scale: f32) -> u32 {
    ((logical as f32) * scale.max(0.1)).round().max(1.0) as u32
}

#[cfg(windows)]
pub(crate) fn capture_live_window_state(window: &AppWindow, prefs: &mut UserPreferences) {
    let window_handle = window.window().window_handle();
    let Ok(handle) = window_handle.window_handle() else {
        return;
    };
    let Some(placement) = capture_window_placement(handle) else {
        return;
    };
    prefs.window_maximized = placement.maximized;
    if placement.minimized {
        return;
    }
    if placement.width > 0 && placement.height > 0 {
        let scale = window.window().scale_factor();
        prefs.last_window_x = Some(placement.x);
        prefs.last_window_y = Some(placement.y);
        prefs.last_window_width = physical_to_logical_extent(placement.width, scale, 760);
        prefs.last_window_height = physical_to_logical_extent(placement.height, scale, 520);
    }
}

#[cfg(not(windows))]
pub(crate) fn capture_live_window_state(window: &AppWindow, prefs: &mut UserPreferences) {
    if is_minimized(window) {
        return;
    }
    let maximized = is_maximized(window);
    prefs.window_maximized = maximized;
    if maximized {
        return;
    }
    let size = window.window().size();
    if size.width > 0 && size.height > 0 {
        let scale = window.window().scale_factor();
        prefs.last_window_width = physical_to_logical_extent(size.width, scale, 760);
        prefs.last_window_height = physical_to_logical_extent(size.height, scale, 520);
    }
    if let Some(pos) = window
        .window()
        .with_winit_window(|w| w.outer_position().ok())
        .flatten()
    {
        prefs.last_window_x = Some(pos.x);
        prefs.last_window_y = Some(pos.y);
    }
}

#[cfg(windows)]
#[allow(clippy::cast_precision_loss)] // Window dimensions are small UI extents.
pub(crate) fn apply_initial_window_state(window: &AppWindow, prefs: &UserPreferences) {
    let logical_w = prefs.last_window_width.max(760);
    let logical_h = prefs.last_window_height.max(520);
    window
        .window()
        .set_size(LogicalSize::new(logical_w as f32, logical_h as f32));
    if let (Some(x), Some(y)) = (prefs.last_window_x, prefs.last_window_y) {
        window.window().set_position(PhysicalPosition::new(x, y));
    }

    let window_handle = window.window().window_handle();
    if let Ok(handle) = window_handle.window_handle() {
        let scale = window.window().scale_factor();
        let phys_w = logical_to_physical_extent(logical_w, scale);
        let phys_h = logical_to_physical_extent(logical_h, scale);
        let applied = apply_window_placement(
            handle,
            prefs.last_window_x,
            prefs.last_window_y,
            phys_w,
            phys_h,
            prefs.window_maximized,
        );
        if applied && !prefs.window_maximized {
            if let Some(placed) = capture_window_placement(handle) {
                window
                    .window()
                    .set_position(PhysicalPosition::new(placed.x, placed.y));
                if placed.width > 0 && placed.height > 0 {
                    window
                        .window()
                        .set_size(PhysicalSize::new(placed.width, placed.height));
                }
            }
        }
    }

    window.window().set_maximized(prefs.window_maximized);
    window.set_window_maximized(if prefs.window_maximized {
        true
    } else {
        is_maximized(window)
    });

    if prefs.window_maximized {
        let weak = window.as_weak();
        Timer::single_shot(Duration::from_millis(0), move || {
            let Some(window) = weak.upgrade() else {
                return;
            };
            if !is_maximized(&window) {
                window.window().set_maximized(true);
                let window_handle = window.window().window_handle();
                if let Ok(handle) = window_handle.window_handle() {
                    if !send_window_command(handle, WindowCommand::Maximize) {
                        tracing::warn!("Failed to maximize window after initial layout");
                    }
                }
            }
            sync_window_maximized(&window);
        });
    }
}

#[cfg(not(windows))]
#[allow(clippy::cast_precision_loss)] // Window dimensions are small UI extents.
pub(crate) fn apply_initial_window_state(window: &AppWindow, prefs: &UserPreferences) {
    let logical_w = prefs.last_window_width.max(760);
    let logical_h = prefs.last_window_height.max(520);
    window
        .window()
        .set_size(LogicalSize::new(logical_w as f32, logical_h as f32));
    if let (Some(x), Some(y)) = (prefs.last_window_x, prefs.last_window_y) {
        window.window().set_position(PhysicalPosition::new(x, y));
    }
    window.window().set_maximized(prefs.window_maximized);
    window.set_window_maximized(prefs.window_maximized);
}

pub(crate) fn sync_window_maximized(window: &AppWindow) {
    window.set_window_maximized(is_maximized(window));
}

pub(crate) fn apply_fullscreen_state(window: &AppWindow, app: &mut AppState, enabled: bool) {
    if enabled && app.pre_fullscreen_maximized.is_none() {
        app.pre_fullscreen_maximized = Some(is_maximized(window));
    }
    window.window().set_fullscreen(enabled);
    let restore_maximized = if enabled {
        false
    } else {
        app.pre_fullscreen_maximized.take().unwrap_or(false)
    };
    #[cfg(windows)]
    {
        let window_handle = window.window().window_handle();
        if let Ok(handle) = window_handle.window_handle() {
            if !set_fullscreen_window_bounds(handle, enabled, restore_maximized) {
                tracing::warn!(
                    enabled,
                    restore_maximized,
                    "Failed to update fullscreen window bounds"
                );
            }
        }
    }
    #[cfg(not(windows))]
    if !enabled && restore_maximized {
        window.window().with_winit_window(|w| {
            w.set_maximized(true);
        });
    }
    if enabled {
        window.set_window_maximized(false);
    } else {
        sync_window_maximized(window);
    }
}

fn resize_direction(edge: i32) -> Option<winit::window::ResizeDirection> {
    match edge {
        0 => Some(winit::window::ResizeDirection::West),
        1 => Some(winit::window::ResizeDirection::East),
        2 => Some(winit::window::ResizeDirection::North),
        3 => Some(winit::window::ResizeDirection::South),
        4 => Some(winit::window::ResizeDirection::NorthWest),
        5 => Some(winit::window::ResizeDirection::NorthEast),
        6 => Some(winit::window::ResizeDirection::SouthWest),
        7 => Some(winit::window::ResizeDirection::SouthEast),
        _ => None,
    }
}

#[cfg(windows)]
pub(crate) fn connect_window_chrome_callbacks(window: &AppWindow) {
    {
        let window_handle = window.window().window_handle();
        if let Ok(handle) = window_handle.window_handle() {
            if !apply_frameless_style(handle) {
                tracing::warn!("Failed to apply frameless window style");
            }
            window.set_window_maximized(is_window_maximized(handle));
        }
    }

    {
        let weak = window.as_weak();
        window.on_begin_drag(move || {
            let Some(window) = weak.upgrade() else {
                return;
            };
            window.window().with_winit_window(|w| {
                if let Err(err) = w.drag_window() {
                    tracing::warn!(error = %err, "Failed to begin window drag");
                }
            });
            let window_handle = window.window().window_handle();
            if let Ok(handle) = window_handle.window_handle() {
                window.set_window_maximized(is_window_maximized(handle));
            }
        });
    }

    {
        let weak = window.as_weak();
        window.on_begin_resize(move |edge| {
            let Some(direction) = resize_direction(edge) else {
                return;
            };
            let Some(window) = weak.upgrade() else {
                return;
            };
            window.window().with_winit_window(|w| {
                if let Err(err) = w.drag_resize_window(direction) {
                    tracing::warn!(error = %err, ?direction, "Failed to begin window resize");
                }
            });
            let window_handle = window.window().window_handle();
            if let Ok(handle) = window_handle.window_handle() {
                window.set_window_maximized(is_window_maximized(handle));
            }
        });
    }

    {
        let weak = window.as_weak();
        window.on_minimize_window(move || {
            let Some(window) = weak.upgrade() else {
                return;
            };
            let window_handle = window.window().window_handle();
            if let Ok(handle) = window_handle.window_handle() {
                if !send_window_command(handle, WindowCommand::Minimize) {
                    tracing::warn!("Failed to minimize window");
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        window.on_toggle_maximize(move || {
            let Some(window) = weak.upgrade() else {
                return;
            };
            let window_handle = window.window().window_handle();
            if let Ok(handle) = window_handle.window_handle() {
                if !send_window_command(handle, WindowCommand::ToggleMaximize) {
                    tracing::warn!("Failed to toggle window maximize state");
                }
                window.set_window_maximized(is_window_maximized(handle));
            }
        });
    }

    {
        let weak = window.as_weak();
        window.on_close_window(move || {
            let Some(window) = weak.upgrade() else {
                return;
            };
            let window_handle = window.window().window_handle();
            if let Ok(handle) = window_handle.window_handle() {
                if !send_window_command(handle, WindowCommand::Close) {
                    tracing::warn!("Failed to close window");
                }
            }
        });
    }
}

#[cfg(not(windows))]
pub(crate) fn connect_window_chrome_callbacks(window: &AppWindow) {
    {
        let is_max = is_maximized(window);
        window.set_window_maximized(is_max);
    }

    {
        let weak = window.as_weak();
        window.on_begin_drag(move || {
            let Some(window) = weak.upgrade() else {
                return;
            };
            window.window().with_winit_window(|w| {
                if let Err(err) = w.drag_window() {
                    tracing::warn!(error = %err, "Failed to begin window drag");
                }
            });
        });
    }

    {
        let weak = window.as_weak();
        window.on_begin_resize(move |edge| {
            let Some(direction) = resize_direction(edge) else {
                return;
            };
            let Some(window) = weak.upgrade() else {
                return;
            };
            window.window().with_winit_window(|w| {
                if let Err(err) = w.drag_resize_window(direction) {
                    tracing::warn!(error = %err, ?direction, "Failed to begin window resize");
                }
            });
        });
    }

    {
        let weak = window.as_weak();
        window.on_minimize_window(move || {
            let Some(window) = weak.upgrade() else {
                return;
            };
            window.window().with_winit_window(|w| {
                w.set_minimized(true);
            });
        });
    }

    {
        let weak = window.as_weak();
        window.on_toggle_maximize(move || {
            let Some(window) = weak.upgrade() else {
                return;
            };
            window.window().with_winit_window(|w| {
                let is_max = w.is_maximized();
                w.set_maximized(!is_max);
                window.set_window_maximized(!is_max);
            });
        });
    }

    {
        let weak = window.as_weak();
        window.on_close_window(move || {
            let Some(window) = weak.upgrade() else {
                return;
            };
            if let Err(err) = window.hide() {
                tracing::warn!(error = %err, "Failed to hide window on close");
            }
        });
    }
}
