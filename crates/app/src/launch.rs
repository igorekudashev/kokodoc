//! Starting the same portable copy again should create another window in the same workspace.
//! Use a local message pipe, scoped to this executable, Windows session and settings directory.
//! Only a list of paths can be sent. Both ends check the other executable before exchanging data.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::mpsc::{self, Receiver};

use eframe::egui;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GetLastError, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX, SECURITY_ANONYMOUS};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId,
    PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE, WaitNamedPipeW,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

const LIMIT: usize = 128 * 1024;

pub struct Listener {
    pipe: File,
    exe: PathBuf,
}

pub enum Launch {
    Forwarded,
    /// If sharing is unavailable, run independently without a listener.
    Start(Option<Listener>),
}

pub fn start(files: &[PathBuf]) -> Launch {
    let Ok(exe) = std::env::current_exe() else { return Launch::Start(None) };
    let mut session = 0;
    if unsafe { ProcessIdToSessionId(std::process::id(), &mut session) } == 0 {
        return Launch::Start(None);
    }
    let mut hash = DefaultHasher::new();
    (&exe, session, kokodoc::settings::folder(), std::env::var_os("KOKODOC_SOFTWARE")).hash(&mut hash);
    let name = format!(r"\\.\pipe\kokodoc-{:016x}", hash.finish());
    let wide: Vec<_> = name.encode_utf16().chain([0]).collect();
    let pipe = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            FILE_FLAG_FIRST_PIPE_INSTANCE | PIPE_ACCESS_DUPLEX,
            PIPE_READMODE_MESSAGE | PIPE_TYPE_MESSAGE | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            1,
            LIMIT as u32,
            0,
            null(),
        )
    };
    if pipe != INVALID_HANDLE_VALUE {
        return Launch::Start(Some(Listener { pipe: unsafe { File::from_raw_handle(pipe) }, exe }));
    }
    let open = || OpenOptions::new().read(true).write(true).security_qos_flags(SECURITY_ANONYMOUS).open(&name);
    let client = open().or_else(|e| {
        if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && unsafe { WaitNamedPipeW(wide.as_ptr(), 300) } != 0 {
            open()
        } else {
            Err(e)
        }
    });
    if let Ok(mut client) = client {
        let mut pid = 0;
        if unsafe { GetNamedPipeServerProcessId(client.as_raw_handle(), &mut pid) } != 0
            && same_exe(pid, &exe)
            && let Some(message) = encode(files)
        {
            unsafe { AllowSetForegroundWindow(pid) };
            let mut answer = [0];
            if client.write(&message).ok() == Some(message.len())
                && client.read_exact(&mut answer).is_ok()
                && answer == [1]
            {
                return Launch::Forwarded;
            }
        }
    }
    Launch::Start(None)
}

fn same_exe(pid: u32, exe: &Path) -> bool {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return false;
    }
    let mut path = vec![0u16; 32768];
    let mut len = path.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len) };
    unsafe { CloseHandle(process) };
    ok != 0 && Path::new(&OsString::from_wide(&path[..len as usize])) == exe
}

fn encode(files: &[PathBuf]) -> Option<Vec<u8>> {
    let mut data = vec![0, 0]; // A launch without arguments is a nonempty message, too.
    for file in files {
        let file = std::path::absolute(file).ok()?;
        data.extend(file.as_os_str().encode_wide().chain([0]).flat_map(u16::to_le_bytes));
        if data.len() > LIMIT {
            return None;
        }
    }
    Some(data)
}

fn decode(data: &[u8]) -> Option<Vec<PathBuf>> {
    if !data.len().is_multiple_of(2) || !data.starts_with(&[0, 0]) || !data.ends_with(&[0, 0]) {
        return None;
    }
    let wide: Vec<_> = data.as_chunks::<2>().0.iter().copied().map(u16::from_le_bytes).collect();
    let files: Vec<_> =
        wide.split(|&v| v == 0).filter(|s| !s.is_empty()).map(|s| PathBuf::from(OsString::from_wide(s))).collect();
    files.iter().all(|p| p.is_absolute()).then_some(files)
}

impl Listener {
    pub fn listen(mut self, ctx: &egui::Context) -> Receiver<Vec<PathBuf>> {
        let (send, receive) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let mut buffer = vec![0; LIMIT];
            let handle = self.pipe.as_raw_handle();
            loop {
                let connected =
                    unsafe { ConnectNamedPipe(handle, null_mut()) != 0 || GetLastError() == ERROR_PIPE_CONNECTED };
                let mut pid = 0;
                if connected
                    && unsafe { GetNamedPipeClientProcessId(handle, &mut pid) } != 0
                    && same_exe(pid, &self.exe)
                    && let Ok(count) = self.pipe.read(&mut buffer)
                    && let Some(files) = decode(&buffer[..count])
                    && send.send(files).is_ok()
                {
                    ctx.request_repaint_of(egui::ViewportId::ROOT);
                    let _ = self.pipe.write_all(&[1]).and_then(|_| self.pipe.flush());
                }
                unsafe { DisconnectNamedPipe(handle) };
            }
        });
        receive
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_launch_preserves_paths_and_an_empty_window() {
        assert_eq!(decode(&encode(&[]).unwrap()), Some(Vec::new()));
        let files = vec![PathBuf::from(r"C:\Мои файлы\Тест 1.vsdx"), PathBuf::from(r"D:\a=b.pdf")];
        assert_eq!(decode(&encode(&files).unwrap()), Some(files));
        assert_eq!(decode(&[0, 0, 1]), None);
        assert_eq!(decode(&[0, 0, 65, 0, 0, 0]), None);
    }
}
