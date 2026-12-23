//! Administrator rights on Windows (F14, task H9): the elevated check and the restart.
//!
//! The only program ever started here is the app's own file, through the standard Windows
//! prompt (`ShellExecuteExW`, verb `runas`). No command shell is involved.

use std::ffi::{c_void, OsStr, OsString};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_CANCELLED, HANDLE};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
};

use crate::core::contract::CoreError;

/// Longest parameter text handed to Windows.
const MAX_PARAMETERS: usize = 30_000;
const SW_SHOWNORMAL: i32 = 1;

/// Whether this process runs elevated, from its own token. False when it cannot be read.
pub(super) fn is_elevated() -> bool {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: the pseudo handle needs no closing; `token` is a valid out pointer.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return false;
    }
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let size = std::mem::size_of::<TOKEN_ELEVATION>() as u32;
    let mut returned = 0u32;
    // SAFETY: `elevation` is valid for `size` bytes; `token` is open and closed once.
    let ok = unsafe {
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            std::ptr::addr_of_mut!(elevation).cast::<c_void>(),
            size,
            &mut returned,
        );
        CloseHandle(token);
        ok
    };
    ok != 0 && elevation.TokenIsElevated != 0
}

/// Appends `arg` quoted by the rules of the C runtime and `CommandLineToArgvW`: backslashes
/// are doubled only before a quote, and a quote gets one more.
fn push_quoted(out: &mut Vec<u16>, arg: &OsStr) {
    const QUOTE: u16 = b'"' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    out.push(QUOTE);
    let mut backslashes = 0usize;
    for c in arg.encode_wide() {
        if c == BACKSLASH {
            backslashes += 1;
        } else {
            if c == QUOTE {
                out.extend(std::iter::repeat_n(BACKSLASH, backslashes + 1));
            }
            backslashes = 0;
        }
        out.push(c);
    }
    // Before the closing quote they must be doubled too.
    out.extend(std::iter::repeat_n(BACKSLASH, backslashes));
    out.push(QUOTE);
}

/// The parameter text for `args`.
fn parameters(args: &[OsString]) -> Result<Vec<u16>, CoreError> {
    let mut out = Vec::new();
    for arg in args {
        if arg.encode_wide().any(|c| c == 0) {
            return Err(CoreError::InvalidInput(
                "A path holds a character that cannot be passed on.".into(),
            ));
        }
        if !out.is_empty() {
            out.push(u16::from(b' '));
        }
        push_quoted(&mut out, arg);
    }
    if out.len() > MAX_PARAMETERS {
        return Err(CoreError::InvalidInput(
            "The list of chosen folders is too long to restart with. Remove some and try again."
                .into(),
        ));
    }
    Ok(out)
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

/// Starts the app's own program elevated with `args`. Returns once Windows reports that the
/// new process exists, so the caller may then close. Blocks while the prompt is open.
pub(super) fn relaunch(args: &[OsString]) -> Result<(), CoreError> {
    let mut params = parameters(args)?;
    params.push(0);
    let program = std::env::current_exe()
        .map_err(|e| CoreError::Io(format!("Could not find the program file: {e}")))?;
    // A thread of its own, so the COM mode asked for cannot clash with the caller's.
    std::thread::spawn(move || run_as(&program, &params))
        .join()
        .unwrap_or_else(|_| Err(CoreError::Io("The restart failed.".into())))
}

fn run_as(program: &Path, params: &[u16]) -> Result<(), CoreError> {
    let file = wide(program.as_os_str());
    let folder = program.parent().map(|p| wide(p.as_os_str()));
    let verb = wide(OsStr::new("runas"));
    // SAFETY: balanced by `CoUninitialize` below when it succeeds.
    let com = unsafe {
        CoInitializeEx(
            std::ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    };
    // SAFETY: plain data; zero is valid for every field.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = params.as_ptr();
    info.lpDirectory = folder.as_ref().map_or(std::ptr::null(), |f| f.as_ptr());
    info.nShow = SW_SHOWNORMAL;
    // SAFETY: every string is NUL-terminated and outlives the call.
    let ok = unsafe { ShellExecuteExW(&mut info) };
    // SAFETY: reads this thread's last error before any other call.
    let code = if ok == 0 {
        unsafe { GetLastError() }
    } else {
        0
    };
    let started = ok != 0 && !info.hProcess.is_null();
    if !info.hProcess.is_null() {
        // SAFETY: the handle was given to this process by the call and is closed once.
        unsafe { CloseHandle(info.hProcess) };
    }
    if com >= 0 {
        // SAFETY: pairs with the successful initialisation above.
        unsafe { CoUninitialize() };
    }
    if started {
        Ok(())
    } else if code == ERROR_CANCELLED {
        Err(CoreError::ElevationDeclined)
    } else {
        Err(CoreError::Io(format!(
            "Windows could not restart the app (error {code})."
        )))
    }
}

/// For tests: what Windows makes of a parameter text.
#[cfg(test)]
fn split(params: &[u16]) -> Vec<OsString> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::UI::Shell::CommandLineToArgvW;
    let mut line: Vec<u16> = "app.exe ".encode_utf16().collect();
    line.extend_from_slice(params);
    line.push(0);
    let mut n = 0;
    // SAFETY: `line` is NUL-terminated; the result is freed once after copying.
    unsafe {
        let argv = CommandLineToArgvW(line.as_ptr(), &mut n);
        assert!(!argv.is_null());
        let out = (1..n as usize)
            .map(|i| {
                let p = *argv.add(i);
                let len = (0..).take_while(|&j| *p.add(j) != 0).count();
                OsString::from_wide(std::slice::from_raw_parts(p, len))
            })
            .collect();
        LocalFree(argv.cast());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::ffi::OsStringExt;

    #[test]
    fn arguments_come_back_unchanged() {
        let long = format!(r"C:\{}\end", "long folder name\\".repeat(20));
        let mut args: Vec<OsString> = [
            "--plain",
            "",
            r"C:\a b\c",
            r"D:\",
            r"D:\trailing\\",
            r#"say "hi" \" now"#,
            "ünï ködé 文件夹",
            "a & del b | c %PATH% ^",
            "tab\there",
            &long,
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        // An unpaired surrogate is a legal Windows name.
        args.push(OsString::from_wide(&[u16::from(b'x'), 0xD800]));
        assert_eq!(split(&parameters(&args).unwrap()), args);
    }

    #[test]
    fn nul_and_oversized_arguments_are_refused() {
        assert!(parameters(&[OsString::from("a\0b")]).is_err());
        assert!(parameters(&[OsString::from("x".repeat(40_000))]).is_err());
    }

    #[test]
    fn elevation_is_read_from_the_token() {
        // Only checks that the query runs; tests normally run without administrator rights.
        let first = is_elevated();
        assert_eq!(first, is_elevated());
    }
}
