use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::ExitCode;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use windows_sys::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_CANCELLED, ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Cryptography::{
    BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    SECURITY_ANONYMOUS, SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId,
    SetNamedPipeHandleState, PIPE_NOWAIT, PIPE_REJECT_REMOTE_CLIENTS, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{GetProcessId, WaitForSingleObject};
use windows_sys::Win32::UI::Shell::{
    IsUserAnAdmin, ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
    SHELLEXECUTEINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

use crate::desktop_delete::{delete_one, DeleteFailure};

pub(crate) const WORKER_ARG: &str = "--elevated-delete-worker";
const PIPE_PREFIX: &str = r"\\.\pipe\ffrm-delete-";
const MAX_FRAME: usize = 256 * 1024;
const GENERIC_READ_WRITE: u32 = 0xc000_0000;

#[derive(Debug)]
pub(crate) enum AdminError {
    Cancelled,
    Failed(String),
}

impl From<io::Error> for AdminError {
    fn from(error: io::Error) -> Self {
        Self::Failed(error.to_string())
    }
}

#[derive(Serialize, Deserialize)]
struct Request {
    path: Vec<u16>,
    unlock: bool,
    force: bool,
}

type Reply = Result<(), DeleteFailure>;

pub(crate) fn is_admin() -> bool {
    unsafe { IsUserAnAdmin() != 0 }
}

pub(crate) struct AdminBatch {
    pipe: File,
    exe: PathBuf,
}

impl AdminBatch {
    pub(crate) fn start() -> Result<Self, AdminError> {
        let exe = std::env::current_exe()?;
        let pipe = start_worker(&exe, launch_elevated)?;
        Ok(Self { pipe, exe })
    }

    pub(crate) fn delete(&mut self, path: &Path, unlock: bool, force: bool) -> io::Result<Reply> {
        if let Some(reason) = unsafe_target(path, &self.exe) {
            return Ok(Err(blocked(reason)));
        }
        write_frame(
            &mut self.pipe,
            &Request {
                path: path.as_os_str().encode_wide().collect(),
                unlock,
                force,
            },
        )?;
        read_frame(&mut self.pipe)?
            .ok_or_else(|| io::Error::other("管理员进程没有返回此项目的结果。"))
    }
}

pub(crate) fn worker(args: &[OsString]) -> ExitCode {
    if let Err(error) = worker_main(args) {
        ffrm::emit_err(&error.to_string());
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn worker_main(args: &[OsString]) -> io::Result<()> {
    let nonce = args
        .first()
        .and_then(|arg| arg.to_str())
        .unwrap_or_default();
    let parent = args
        .get(1)
        .and_then(|arg| arg.to_str())
        .and_then(|arg| arg.parse::<u32>().ok());
    if args.len() != 2 || nonce.len() != 32 || !nonce.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(io::Error::other("管理员删除启动参数无效。"));
    }
    let mut pipe = connect_to_parent(
        nonce,
        parent
            .filter(|pid| *pid != 0)
            .ok_or_else(|| io::Error::other("管理员删除缺少父进程信息。"))?,
    )?;
    let exe = std::env::current_exe()?;
    while let Some(request) = read_frame::<Request>(&mut pipe)? {
        let path = PathBuf::from(OsString::from_wide(&request.path));
        let result = if let Some(reason) = unsafe_target(&path, &exe) {
            Err(blocked(reason))
        } else {
            delete_one(&path, request.unlock, request.force)
        };
        write_frame(&mut pipe, &result)?;
    }
    Ok(())
}

fn blocked(reason: impl Into<String>) -> DeleteFailure {
    DeleteFailure {
        reason: reason.into(),
        during_unlock: false,
        access_denied: false,
    }
}

fn unsafe_target(path: &Path, exe: &Path) -> Option<&'static str> {
    if !path.is_absolute()
        || !matches!(
            path.components().next(),
            Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)
                    | Prefix::UNC(..) | Prefix::VerbatimUNC(..))
        )
        || path.as_os_str().encode_wide().any(|unit| unit == 0)
    {
        return Some("管理员删除只接受完整的文件或文件夹路径。");
    }
    if let Some(reason) = ffrm::block_reason(path) {
        return Some(reason);
    }
    if let (Ok(path), Ok(exe)) = (path.canonicalize(), exe.canonicalize()) {
        if exe.starts_with(path) {
            return Some("不能用管理员删除正在运行的 ffrm 或其所在目录。");
        }
    }
    None
}

fn start_worker(
    exe: &Path,
    launch: impl FnOnce(&Path, &str) -> Result<OwnedHandle, AdminError>,
) -> Result<File, AdminError> {
    let mut bytes = [0u8; 16];
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status < 0 {
        return Err(AdminError::Failed(
            "无法创建本次管理员删除的通信通道。".into(),
        ));
    }
    let nonce = bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let name = pipe_name(&nonce);
    let pipe = own_handle(unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            8192,
            8192,
            0,
            null(),
        )
    })?;
    let process = launch(exe, &nonce)?;
    accept_worker(pipe.as_raw_handle(), process.as_raw_handle())?;
    Ok(File::from(pipe))
}

fn launch_elevated(exe: &Path, nonce: &str) -> Result<OwnedHandle, AdminError> {
    // 命令行只传会话标识和进程号，文件路径不会拼进命令行。
    let args = wide(format!("{WORKER_ARG} {nonce} {}", std::process::id()));
    let verb = wide("runas");
    let file = wide(exe);
    let dir = wide(exe.parent().unwrap_or(exe));
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = args.as_ptr();
    info.lpDirectory = dir.as_ptr();
    info.nShow = SW_HIDE;
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(ERROR_CANCELLED as i32) {
            Err(AdminError::Cancelled)
        } else {
            Err(error.into())
        };
    }
    own_handle(info.hProcess).map_err(AdminError::from)
}

fn accept_worker(pipe: HANDLE, process: HANDLE) -> io::Result<()> {
    let expected = unsafe { GetProcessId(process) };
    if expected == 0 {
        return Err(io::Error::last_os_error());
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if unsafe { ConnectNamedPipe(pipe, null_mut()) } != 0 {
            break;
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error().map(|code| code as u32) {
            Some(ERROR_PIPE_CONNECTED) => break,
            Some(ERROR_PIPE_LISTENING) => {}
            _ => return Err(error),
        }
        if unsafe { WaitForSingleObject(process, 20) } == WAIT_OBJECT_0
            || Instant::now() >= deadline
        {
            return Err(io::Error::other("管理员进程未能建立连接。"));
        }
    }
    check_peer(pipe, expected, GetNamedPipeClientProcessId)?;
    if unsafe { SetNamedPipeHandleState(pipe, &PIPE_WAIT, null(), null()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn connect_to_parent(nonce: &str, parent: u32) -> io::Result<File> {
    let name = pipe_name(nonce);
    // 高权限进程连接低权限管道时禁止服务端模拟客户端身份。
    let handle = own_handle(unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ_WRITE,
            0,
            null(),
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS,
            null_mut(),
        )
    })?;
    check_peer(handle.as_raw_handle(), parent, GetNamedPipeServerProcessId)?;
    Ok(File::from(handle))
}

fn check_peer(
    handle: HANDLE,
    expected: u32,
    get_pid: unsafe extern "system" fn(HANDLE, *mut u32) -> i32,
) -> io::Result<()> {
    let mut pid = 0;
    if unsafe { get_pid(handle, &mut pid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if pid != expected {
        return Err(io::Error::other("管理员删除通信进程不匹配。"));
    }
    Ok(())
}

fn own_handle(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }
}

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

fn pipe_name(nonce: &str) -> Vec<u16> {
    wide(format!("{PIPE_PREFIX}{nonce}"))
}

fn write_frame(pipe: &mut impl Write, value: &impl Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > MAX_FRAME {
        return Err(io::Error::other("管理员删除消息过长。"));
    }
    pipe.write_all(&(bytes.len() as u32).to_le_bytes())?;
    pipe.write_all(&bytes)
}

fn read_frame<T: DeserializeOwned>(pipe: &mut impl Read) -> io::Result<Option<T>> {
    let mut header = [0u8; 4];
    match pipe.read(&mut header[..1]) {
        Ok(0) => return Ok(None),
        Err(error) if error.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) => return Ok(None),
        other => other?,
    };
    pipe.read_exact(&mut header[1..])?;
    let len = u32::from_le_bytes(header) as usize;
    if len == 0 || len > MAX_FRAME {
        return Err(io::Error::other("管理员删除消息长度无效。"));
    }
    let mut bytes = vec![0; len];
    pipe.read_exact(&mut bytes)?;
    Ok(Some(serde_json::from_slice(&bytes)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::windows::io::AsHandle;
    use std::process::Command;

    #[test]
    fn preserves_non_unicode_paths_and_checks_frames() {
        let request = Request {
            path: vec![67, 58, 92, 0xd800],
            unlock: true,
            force: false,
        };
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &request).unwrap();
        let decoded: Request = read_frame(&mut bytes.as_slice()).unwrap().unwrap();
        assert_eq!(decoded.path, request.path);
        assert!(decoded.unlock && !decoded.force);
        assert!(read_frame::<Request>(&mut &bytes[..bytes.len() - 1]).is_err());
        assert!(read_frame::<Request>(&mut &u32::MAX.to_le_bytes()[..]).is_err());
    }

    #[test]
    fn blocks_device_paths_and_protected_roots() {
        let exe = std::env::current_exe().unwrap();
        for path in [
            Path::new(r"\\.\NUL"),
            Path::new(r"\\?\GLOBALROOT\Device\HarddiskVolume1"),
            Path::new(r"C:\"),
            &exe,
        ] {
            assert!(unsafe_target(path, &exe).is_some(), "{path:?}");
        }
    }

    #[test]
    fn worker_subprocess_fixture() {
        let Some(nonce) = std::env::var_os("FFRM_TEST_WORKER_NONCE") else {
            return;
        };
        let parent = std::env::var_os("FFRM_TEST_WORKER_PARENT").unwrap();
        worker_main(&[nonce, parent]).unwrap();
    }

    #[test]
    fn one_worker_services_a_batch_and_reports_each_result() {
        let exe = std::env::current_exe().unwrap();
        let root = std::env::temp_dir().join(format!("ffrm-admin-worker-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let first = root.join("第一份文件.txt");
        let last = root.join("second file.txt");
        fs::write(&first, b"one").unwrap();
        fs::write(&last, b"two").unwrap();

        let mut child = None;
        // 使用普通子进程验证真实的双向管道和删除流程，测试时不触发 UAC。
        let pipe = start_worker(&exe, |exe, nonce| {
            let process = Command::new(exe)
                .args(["--exact", "elevation::tests::worker_subprocess_fixture"])
                .env("FFRM_TEST_WORKER_NONCE", nonce)
                .env("FFRM_TEST_WORKER_PARENT", std::process::id().to_string())
                .spawn()?;
            let handle = process.as_handle().try_clone_to_owned()?;
            child = Some(process);
            Ok(handle)
        })
        .unwrap();
        let mut batch = AdminBatch { pipe, exe };
        let first_result = batch.delete(&first, false, false).unwrap();
        let blocked_result = batch.delete(Path::new(r"C:\"), false, false).unwrap();
        let missing_result = batch.delete(&root.join("missing"), false, false).unwrap();
        let last_result = batch.delete(&last, false, false).unwrap();
        drop(batch);
        let status = child.unwrap().wait().unwrap();
        fs::remove_dir(&root).unwrap();

        assert!(status.success());
        assert!(first_result.is_ok());
        assert!(blocked_result.is_err());
        assert!(!missing_result.unwrap_err().access_denied);
        assert!(last_result.is_ok());
    }

    #[test]
    fn cancelling_launch_never_opens_a_batch() {
        let exe = std::env::current_exe().unwrap();
        assert!(matches!(
            start_worker(&exe, |_, _| Err(AdminError::Cancelled)),
            Err(AdminError::Cancelled)
        ));
    }
}
