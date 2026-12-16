mod config;
mod desktop_delete;
#[cfg(windows)]
mod elevation;
mod gui;
mod mcp;
mod menu;
mod platform;
mod update;

use std::process::ExitCode;

fn launch_window(args: &[std::ffi::OsString]) -> bool {
    match args.first() {
        None => true,
        Some(arg) => {
            let text = arg.to_string_lossy();
            !text.starts_with('-')
                && !matches!(text.as_ref(), "status" | "unlock" | "delete" | "mcp")
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    #[cfg(windows)]
    if args.first().and_then(|arg| arg.to_str()) == Some(elevation::WORKER_ARG) {
        return elevation::worker(&args[1..]);
    }
    if args.first().and_then(|arg| arg.to_str()) == Some("mcp") {
        if args.len() != 1 {
            ffrm::emit_err("mcp 不接受其他参数");
            return ExitCode::from(1);
        }
        return mcp::serve();
    }
    if launch_window(&args) {
        let paths = args.into_iter().map(std::path::PathBuf::from).collect();
        detach_console();
        gui::run(paths);
        return ExitCode::SUCCESS;
    }
    let parsed = match ffrm::parse_args(args) {
        Ok(parsed) => parsed,
        Err(error) => {
            ffrm::emit_err(&error);
            ffrm::emit_err("运行 ffrm --help 查看用法");
            return ExitCode::from(1);
        }
    };
    match parsed {
        ffrm::Parsed::Help => {
            print!("{}", ffrm::help_text());
            ExitCode::SUCCESS
        }
        ffrm::Parsed::Version => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        ffrm::Parsed::Run(command) => match ffrm::execute(&command) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                ffrm::emit_err(&error);
                ExitCode::from(1)
            }
        },
    }
}

#[cfg(windows)]
fn detach_console() {
    use windows_sys::Win32::System::Console::FreeConsole;
    unsafe { FreeConsole() };
}

#[cfg(not(windows))]
fn detach_console() {}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::launch_window;

    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().copied().map(OsString::from).collect()
    }

    #[test]
    fn paths_open_the_window() {
        assert!(launch_window(&[]));
        assert!(launch_window(&args(&[r"D:\temp\a.txt"])));
        assert!(!launch_window(&args(&["status", r"D:\temp\a.txt"])));
        assert!(!launch_window(&args(&["mcp"])));
        assert!(!launch_window(&args(&["--help"])));
        assert!(!launch_window(&args(&["--version"])));
    }
}
