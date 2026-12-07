//! Win32 window and message pump.
//!
//! The window procedure is the single owner of window state: it folds raw
//! keyboard, mouse and lifecycle messages into an [`InputState`] plus a set of
//! [`FrameEvents`] flags. [`Window::pump`] only drains the queue, so the game
//! loop never touches `user32` types and stays platform independent.

use std::collections::VecDeque;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, HBRUSH, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_MENU, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::{
    ClipCursor, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
    GetMessageW, GetWindowLongPtrW, GetWindowLongW, GetWindowRect, LoadCursorW, PeekMessageW,
    PostQuitMessage, RegisterClassW, SetWindowLongPtrW, SetWindowLongW, SetWindowPos, ShowWindow,
    TranslateMessage, CS_HREDRAW, CS_OWNDC, CS_VREDRAW, CW_USEDEFAULT, GWLP_USERDATA, GWL_STYLE,
    HWND_TOP, IDC_ARROW, MSG, PM_REMOVE, SW_SHOWDEFAULT, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, WINDOW_EX_STYLE, WM_ACTIVATEAPP,
    WM_CHAR, WM_CLOSE, WM_DESTROY, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEWHEEL, WM_QUIT, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SETFOCUS, WM_SIZE, WM_SYSKEYDOWN, WM_SYSKEYUP, WNDCLASSW, WNDCLASS_STYLES,
    WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
};

use super::input::{InputState, Key};

/// `RAWINPUTHEADER::dwType` for a mouse report. The `windows` crate does not
/// Wheel notches accumulated between pumps.
const WHEEL_CLAMP: f32 = 4.0;

/// Relative mouse motion delivered so far, and whether `WM_INPUT` has proved to
/// work at all.
///
/// Window state the procedure owns but the game loop reads.
///
/// It lives behind a stable heap address because `GWLP_USERDATA` points at it,
/// which is why [`Window`] boxes it.
struct WindowState {
    input: InputState,
    events: FrameEvents,
    /// Wheel notches seen since the last read.
    wheel: f32,
    /// Whether `RegisterRawInputDevices` succeeded for this window.
    quit: bool,
    /// Text keys pressed since the last drain, with the modifiers they carried.
    ///
    /// The game only needs held-key state, but a text field needs to know that
    /// `a` was typed rather than merely held, so the console consumes these.
    typed: VecDeque<TypedKey>,
}

/// One printable key press, as the console needs to see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TypedKey {
    /// The character produced, if the key was printable.
    pub character: Option<char>,
    /// `VK_*` code, for the keys that produce no character.
    pub virtual_key: u16,
    pub control: bool,
    pub shift: bool,
    pub alt: bool,
}

impl TypedKey {
    /// Feed this into a console, which owns the editing rules.
    pub fn as_console_key(&self) -> crate::core::console::KeyPress {
        crate::core::console::KeyPress {
            character: self.character,
            virtual_key: self.virtual_key,
            control: self.control,
            shift: self.shift,
        }
    }
}

/// What happened to the window while the message queue was drained.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameEvents {
    /// The user asked to close, or `WM_DESTROY` arrived.
    pub quit: bool,
    /// The client area changed size, so the swap chain needs rebuilding.
    pub resized: bool,
    /// The client area just became non-empty.
    pub restored: bool,
    /// The client area just became empty.
    pub minimized: bool,
    /// Keyboard focus arrived.
    pub activated: bool,
    /// Keyboard focus left, so held keys were released.
    pub deactivated: bool,
    /// F11 or Alt+Enter asked to switch between windowed and fullscreen.
    pub toggle_fullscreen: bool,
}

impl FrameEvents {
    fn merge(&mut self, other: FrameEvents) {
        self.quit |= other.quit;
        self.resized |= other.resized;
        self.restored |= other.restored;
        self.minimized |= other.minimized;
        self.activated |= other.activated;
        self.deactivated |= other.deactivated;
        self.toggle_fullscreen |= other.toggle_fullscreen;
    }
}

/// An owned top-level window.
pub struct Window {
    hwnd: HWND,
    instance: HINSTANCE,
    state: Box<WindowState>,
    /// Kept alive because `CreateWindowExW` copied the title, but resizing and
    /// later `SetWindowText` calls still want it.
    title: Vec<u16>,
    /// Style and rectangle to restore when leaving fullscreen.
    windowed_style: i32,
    windowed_rect: RECT,
    fullscreen: bool,
}

impl Window {
    /// Create and show a window with a `width` x `height` client area.
    pub fn new(title: &str, width: u32, height: u32) -> windows::core::Result<Window> {
        let title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: called with no module name, so it returns this image's handle.
        let instance = unsafe { GetModuleHandleW(None)?.into() };

        let class_name: Vec<u16> = WINDOW_CLASS
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        // SAFETY: `class_name` and the stock cursor outlive the registration.
        let cursor = unsafe { LoadCursorW(None, IDC_ARROW)? };
        let class = WNDCLASSW {
            style: WNDCLASS_STYLES(CS_HREDRAW.0 | CS_VREDRAW.0 | CS_OWNDC.0),
            lpfnWndProc: Some(window_procedure),
            hInstance: instance,
            hCursor: cursor,
            hbrBackground: HBRUSH(std::ptr::null_mut()),
            lpszClassName: windows::core::PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        // A duplicate registration returns 0, which is harmless here.
        // SAFETY: `class` is initialised and both strings outlive the call.
        unsafe { RegisterClassW(&class) };

        let mut state = Box::new(WindowState {
            input: InputState::new(),
            events: FrameEvents::default(),
            wheel: 0.0,
            quit: false,
            typed: VecDeque::new(),
        });

        // SAFETY: standard window creation on the current thread.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                windows::core::PCWSTR(class_name.as_ptr()),
                windows::core::PCWSTR(title.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                width.max(64) as i32,
                height.max(64) as i32,
                None,
                None,
                Some(instance),
                None,
            )?
        };

        // Hand the state to the procedure, then hand ownership back to the
        // struct. `GWLP_USERDATA` is cleared in `Drop` before the box dies.
        // SAFETY: `hwnd` is fresh and the pointer stays valid while it is set.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&mut *state as *mut WindowState) as isize);
        }

        // SAFETY: the window was just created on this thread.
        let _ = unsafe { ShowWindow(hwnd, SW_SHOWDEFAULT) };

        // Remember the windowed geometry so leaving fullscreen can put the
        // window back exactly where the player left it.
        let mut windowed_rect = RECT::default();
        // SAFETY: `hwnd` is live and `windowed_rect` is a valid out pointer.
        let _ = unsafe { GetWindowRect(hwnd, &mut windowed_rect) };
        // SAFETY: reading the style of a window we own.
        let windowed_style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) };

        Ok(Window {
            hwnd,
            instance,
            state,
            title,
            windowed_style,
            windowed_rect,
            fullscreen: false,
        })
    }

    /// Whether the window is currently covering a monitor borderlessly.
    #[inline]
    pub fn is_fullscreen(&self) -> bool {
        self.fullscreen
    }

    /// Switch between windowed and borderless fullscreen.
    ///
    /// Borderless rather than exclusive: the swap chain stays in windowed mode,
    /// so a monitor change, an alt-tab or a driver reset cannot leave the device
    /// in a mode it cannot present. Windows still treats it as a real fullscreen
    /// window for composition and input.
    pub fn set_fullscreen(&mut self, fullscreen: bool) {
        if fullscreen == self.fullscreen {
            return;
        }
        if fullscreen {
            // SAFETY: all calls operate on the live window we own.
            unsafe {
                self.windowed_style = GetWindowLongW(self.hwnd, GWL_STYLE);
                let _ = GetWindowRect(self.hwnd, &mut self.windowed_rect);

                let monitor = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTOPRIMARY);
                let mut info = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                let rect = if GetMonitorInfoW(monitor, &mut info).as_bool() {
                    info.rcMonitor
                } else {
                    self.windowed_rect
                };

                // A popup window with no frame covers the monitor exactly; the
                // style change has to be followed by `SWP_FRAMECHANGED` or the
                // non-client area is not recalculated.
                SetWindowLongW(
                    self.hwnd,
                    GWL_STYLE,
                    (WS_POPUP.0 | WS_VISIBLE.0) as i32,
                );
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOP),
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_FRAMECHANGED | SWP_NOOWNERZORDER,
                );
            }
        } else {
            // SAFETY: restoring the style and rectangle captured on the way in.
            unsafe {
                SetWindowLongW(self.hwnd, GWL_STYLE, self.windowed_style);
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOP),
                    self.windowed_rect.left,
                    self.windowed_rect.top,
                    self.windowed_rect.right - self.windowed_rect.left,
                    self.windowed_rect.bottom - self.windowed_rect.top,
                    SWP_FRAMECHANGED | SWP_NOOWNERZORDER,
                );
            }
        }
        self.fullscreen = fullscreen;
        // The size change is delivered as `WM_SIZE`, but a caller that resizes
        // the swap chain in the same frame should not have to wait for it.
        self.state.events.resized = true;
    }

    /// Flip between windowed and borderless fullscreen.
    pub fn toggle_fullscreen(&mut self) {
        let target = !self.fullscreen;
        self.set_fullscreen(target);
    }

    #[inline]
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    #[inline]
    pub fn hinstance(&self) -> HINSTANCE {
        self.instance
    }

    #[inline]
    pub fn title(&self) -> String {
        String::from_utf16_lossy(&self.title[..self.title.len().saturating_sub(1)])
    }

    /// Drain the message queue and return the resulting input state.
    ///
    /// The returned borrow lasts until the next `pump`, which keeps a single
    /// `UserCmd` build from racing the procedure.
    pub fn pump(&mut self) -> &InputState {
        // SAFETY: `MSG` is a valid out parameter; `PeekMessageW` only writes it.
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    self.state.events.quit = true;
                    self.state.quit = true;
                }
                // No text input yet, but TranslateMessage is what turns key
                // presses into WM_CHAR for any future console or chat entry.
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if self.state.quit {
            self.state.events.quit = true;
        }
        &self.state.input
    }

    /// Block until a message arrives, then dispatch it. Used on the first frame
    /// so the window paints before the first expensive frame.
    pub fn wait_message(&mut self) {
        // SAFETY: `MSG` is a valid out parameter.
        unsafe {
            let mut msg = MSG::default();
            if GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    /// Events observed so far, leaving the snapshot in place.
    pub fn events(&self) -> FrameEvents {
        self.state.events
    }

    /// Events observed so far, clearing the snapshot.
    pub fn take_events(&mut self) -> FrameEvents {
        std::mem::take(&mut self.state.events)
    }

    /// Wheel notches accumulated since the previous call, then cleared.
    pub fn take_wheel(&mut self) -> f32 {
        std::mem::take(&mut self.state.wheel).clamp(-WHEEL_CLAMP, WHEEL_CLAMP)
    }

    /// Client area in pixels, never smaller than `1x1` so callers can divide.
    pub fn client_size(&self) -> (u32, u32) {
        let mut rect = RECT::default();
        // SAFETY: `rect` is a valid out parameter for a window we own.
        if unsafe { GetClientRect(self.hwnd, &mut rect) }.is_err() {
            return (1, 1);
        }
        (
            (rect.right - rect.left).max(1) as u32,
            (rect.bottom - rect.top).max(1) as u32,
        )
    }

    /// Set the mouse sensitivity used by this window's input state.
    pub fn set_sensitivity(&mut self, sensitivity: f32) {
        self.state.input.set_sensitivity(sensitivity);
    }

/// Key and mouse state, for callers that are not currently pumping.
    pub fn input(&self) -> &InputState {
        &self.state.input
    }

    /// Fold a polled cursor movement into the view angles.
    ///
    /// This is the mouse-look path the game loop uses: it reads where the locked
    /// cursor ended up rather than waiting for a message, so it works whether or
    /// not raw input is being delivered.
    pub fn add_mouse_delta(&mut self, dx: f32, dy: f32) {
        self.state.input.add_mouse_delta(dx, dy);
    }

    /// Take every key press since the last call, in order.
    ///
    /// A text field needs presses rather than held-key state, so this is drained
    /// once per frame by whoever is typing: the console, or a menu.
    pub fn take_typed_keys(&mut self) -> Vec<TypedKey> {
        self.state.typed.drain(..).collect()
    }

    /// Put a key press back at the front of the queue.
    ///
    /// The console inspects a press before deciding whether it wants it, and a
    /// rejected press still has to reach the game.
    pub fn unshift_typed_key(&mut self, key: TypedKey) {
        self.state.typed.push_front(key);
    }

    /// Key and mouse state for a frame, without draining the typed queue.
    pub fn peek_typed_keys(&self) -> &VecDeque<TypedKey> {
        &self.state.typed
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: clear the user data so the procedure stops dereferencing the
        // box, then destroy the window. The box itself is dropped afterwards by
        // the compiler, which is why it is boxed in the first place.
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            DestroyWindow(self.hwnd).ok();
        }
    }
}

const WINDOW_CLASS: &str = "RealEngineWindow";

/// The modifier keys held right now.
///
/// `GetKeyState` returns a `short` whose high bit is set while the key is down.
fn modifier_keys() -> Vec<u16> {
    let mut held = Vec::new();
    for key in [VK_SHIFT, VK_CONTROL, VK_MENU] {
        // SAFETY: the call takes a virtual key code and has no other contract.
        if unsafe { GetKeyState(key.0 as i32) } < 0 {
            held.push(key.0);
        }
    }
    held
}

/// Bring the window to the top of the z-order without stealing focus.
pub fn raise(hwnd: HWND) {
    // SAFETY: pure ordering call on a window we own.
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOP),
            0,
            0,
            0,
            0,
            SWP_NOSIZE | SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
}

/// Release the cursor and let it roam the desktop again.
///
/// Called when the window loses focus or closes: a surviving clip would leave the
/// cursor trapped over a window that is no longer in front. Mouse look itself
/// lives in [`CursorLock`](crate::platform::CursorLock).
pub fn ungrab_cursor() {
    // SAFETY: a null rectangle is the documented way to clear the clip.
    unsafe {
        let _ = ClipCursor(None);
    }
}

/// Window procedure.
///
/// Everything that changes engine-visible state is handled here; anything else
/// falls through to `DefWindowProcW`.
unsafe extern "system" fn window_procedure(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: the pointer is installed immediately after `CreateWindowExW` and
    // cleared in `Drop`, so it is either null or a live box we own.
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState;
    if ptr.is_null() {
        // Messages arrive during creation, before the state exists.
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *ptr;
    let vk = wparam.0 as u16;
    let mut events = FrameEvents::default();

    match msg {
        WM_QUIT => events.quit = true,
WM_CLOSE | WM_DESTROY => {
            events.quit = true;
            state.quit = true;
            // The cursor is released here because the window is about to vanish;
            // a surviving clip would strand it on the desktop.
            ungrab_cursor();
            // SAFETY: posts to this thread's queue, which owns the window.
            PostQuitMessage(0);
        }
        WM_SIZE => {
            if wparam.0 == 0 {
                events.minimized = true;
            } else {
                events.resized = true;
                events.restored = true;
            }
        }
WM_SETFOCUS => events.activated = true,
WM_KILLFOCUS | WM_ACTIVATEAPP => {
            if msg == WM_KILLFOCUS {
                events.activated = false;
            }
            events.deactivated = true;
            // A key held while focus is lost never receives its key-up, which
            // would leave the player walking into a wall forever.
            state.input.release_all();
            // The cursor is released here too, or alt-tabbing would leave it
            // trapped in a window that is no longer in front.
            ungrab_cursor();
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            if let Some(key) = Key::from_vk(vk) {
                state.input.set_key(key, true);
            }
            // Record the press with its modifiers so a text field can tell a
            // typed `a` from a held one. The character is filled in by WM_CHAR,
            // which the message loop requests via TranslateMessage.
            let modifiers = modifier_keys();
            state.typed.push_back(TypedKey {
                character: None,
                virtual_key: vk,
                control: modifiers.contains(&VK_CONTROL.0),
                shift: modifiers.contains(&VK_SHIFT.0),
                alt: modifiers.contains(&VK_MENU.0),
            });
            // F11 and Alt+Enter are the two shortcuts every Windows game
            // honours. Handled here rather than in the game loop because the
            // console may swallow the typed key before the loop sees it.
            if !is_key_repeat(lparam)
                && (vk == 0x7A || (vk == 0x0D && modifiers.contains(&VK_MENU.0)))
            {
                events.toggle_fullscreen = true;
            }
        }
        WM_CHAR => {
            // Only printable characters reach the console; Backspace and Enter
            // arrive as WM_KEYDOWN above with their VK codes.
            let ch = (wparam.0 & 0xffff) as u16 as i32;
            if ch >= 0x20 && ch != 0x7f {
                let modifiers = modifier_keys();
                let character = char::from_u32(ch as u32);
                // Attach the character to the press recorded a moment ago.
                if let Some(last) = state.typed.back_mut() {
                    if last.virtual_key == 0 {
                        last.character = character;
                    } else {
                        state.typed.push_back(TypedKey {
                            character,
                            virtual_key: 0,
                            control: modifiers.contains(&VK_CONTROL.0),
                            shift: modifiers.contains(&VK_SHIFT.0),
                            alt: modifiers.contains(&VK_MENU.0),
                        });
                    }
                } else {
                    state.typed.push_back(TypedKey {
                        character,
                        virtual_key: 0,
                        control: modifiers.contains(&VK_CONTROL.0),
                        shift: modifiers.contains(&VK_SHIFT.0),
                        alt: modifiers.contains(&VK_MENU.0),
                    });
                }
            }
        }
        WM_KEYUP | WM_SYSKEYUP => {
            if let Some(key) = Key::from_vk(vk) {
                state.input.set_key(key, false);
            }
        }
        WM_LBUTTONDOWN | WM_MBUTTONDOWN | WM_RBUTTONDOWN => {
            if let Some(key) = Key::from_mouse_button(mouse_index_of(msg)) {
                state.input.set_key(key, true);
            }
        }
        WM_LBUTTONUP | WM_MBUTTONUP | WM_RBUTTONUP => {
            if let Some(key) = Key::from_mouse_button(mouse_index_of(msg)) {
                state.input.set_key(key, false);
            }
        }
        WM_MOUSEWHEEL => {
            // HIWORD of wParam is the wheel delta in half-notches, signed.
            let notches = ((wparam.0 >> 16) & 0xffff) as u16 as i16 as f32 / 120.0;
            state.wheel = (state.wheel + notches).clamp(-WHEEL_CLAMP, WHEEL_CLAMP);
        }
        _ => {}
    }
    state.events.merge(events);

    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// 0 for left, 1 for middle, 2 for right.
fn mouse_index_of(msg: u32) -> u32 {
    match msg {
        WM_LBUTTONDOWN | WM_LBUTTONUP => 0,
        WM_MBUTTONDOWN | WM_MBUTTONUP => 1,
        _ => 2,
    }
}

/// The 30th bit of WM_KEYDOWN/WM_SYSKEYDOWN lParam is set for auto-repeat.
#[inline]
fn is_key_repeat(lparam: LPARAM) -> bool {
    (lparam.0 as u32 & (1 << 30)) != 0
}

#[cfg(test)]
mod tests {
    use super::{is_key_repeat, LPARAM};

    #[test]
    fn initial_key_down_is_not_a_repeat() {
        assert!(!is_key_repeat(LPARAM(0)));
    }

    #[test]
    fn auto_repeated_key_down_is_detected() {
        assert!(is_key_repeat(LPARAM(1 << 30)));
    }
}
