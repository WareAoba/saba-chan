//! Windows가 반투명 창 아래에 제목 표시줄 버튼을 한 번 더 그리지 않게 한다.
//! tao는 decorations(false)에서도 WS_CAPTION을 남기고, 창을 다시 보이거나 최대화할 때 스타일을 복원한다.

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// 창을 만든 스레드에서 한 번 호출한다. 시스템 메뉴, 크기 조절, 최소화·최대화 기능은 그대로 둔다.
pub fn use_custom_caption(hwnd: isize) {
    let hwnd = hwnd as HWND;
    // 이 창에만 설치한다. 콜백은 외부 상태를 빌리지 않고 창이 파괴될 때 해제한다.
    unsafe {
        if SetWindowSubclass(hwnd, Some(custom_caption), 1, 0) == 0 {
            tracing::warn!("Could not keep the system caption hidden across window style changes");
        }
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        if style & WS_CAPTION == 0 {
            return;
        }
        if SetWindowLongW(hwnd, GWL_STYLE, (style & !WS_CAPTION) as i32) == 0
            || SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
            ) == 0
        {
            tracing::warn!("Could not hide the system caption: {}", std::io::Error::last_os_error());
        }
    }
}

unsafe extern "system" fn custom_caption(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, id: usize, _: usize) -> LRESULT {
    unsafe {
        if msg == WM_NCDESTROY {
            RemoveWindowSubclass(hwnd, Some(custom_caption), id);
        } else if msg == WM_STYLECHANGING && wp as i32 == GWL_STYLE && lp != 0 {
            // WM_STYLECHANGING 동안에만 Windows가 건넨 STYLESTRUCT의 새 값을 바꿀 수 있다.
            (*(lp as *mut STYLESTRUCT)).styleNew &= !WS_CAPTION;
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// tao는 보이기·최대화·복원 때 창 스타일 전체를 다시 쓴다. 실제 창에 그 순서를 적용한다.
    #[test]
    fn restores_without_system_caption_and_keeps_window_commands() {
        for base in [WS_OVERLAPPEDWINDOW, WS_OVERLAPPEDWINDOW & !WS_THICKFRAME] {
            let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
            unsafe {
                let hwnd = CreateWindowExW(
                    WS_EX_APPWINDOW,
                    class.as_ptr(),
                    std::ptr::null(),
                    base,
                    0,
                    0,
                    480,
                    300,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
                assert!(!hwnd.is_null());
                let style = || GetWindowLongW(hwnd, GWL_STYLE) as u32;
                let initial = style();
                assert_eq!(initial & WS_CAPTION, WS_CAPTION);
                use_custom_caption(hwnd as isize);
                let first = style();
                let fullscreen = initial & !WS_OVERLAPPEDWINDOW;
                let applied = [initial | WS_MAXIMIZE, initial, fullscreen, initial].map(|requested| {
                    SetWindowLongW(hwnd, GWL_STYLE, requested as i32);
                    (style(), requested)
                });
                let has_menu = !GetSystemMenu(hwnd, 0).is_null();
                DestroyWindow(hwnd);
                assert_eq!(first, initial & !WS_CAPTION);
                assert!(has_menu);
                for (actual, requested) in applied {
                    assert_eq!(actual, requested & !WS_CAPTION);
                }
            }
        }
    }
}
