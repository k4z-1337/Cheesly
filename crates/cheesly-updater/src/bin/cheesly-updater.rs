use cheesly_security::verify_authenticode;
use clap::Parser;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Parser)]
#[command(
    name = "cheesly-updater",
    about = "Safe standalone updater with health handshake and auto-rollback"
)]
struct Args {
    #[arg(long)]
    parent_pid: u32,
    #[arg(long)]
    app_dir: PathBuf,
    #[arg(long)]
    staged_dir: PathBuf,
    #[arg(long)]
    backup_dir: PathBuf,
    #[arg(long)]
    target_exe: String,
    #[arg(long)]
    handshake_file: PathBuf,
    #[arg(long)]
    handshake_nonce: String,
    #[arg(long)]
    new_version: String,
    #[arg(long)]
    rollback_notice_file: PathBuf,
    #[arg(long, default_value_t = 15)]
    handshake_timeout_secs: u64,
    #[arg(long, default_value_t = false)]
    require_authenticode: bool,
}

fn main() {
    let args = Args::parse();
    if let Err(err) = run(&args) {
        eprintln!("[cheesly-updater] FATAL: {err}");
        let _ = write_notice(
            &args.rollback_notice_file,
            &format!("Update to {} failed: {err}", args.new_version),
        );
        std::process::exit(1);
    }
}

fn run(args: &Args) -> Result<(), String> {
    // 1. Refuse to apply any unverified staged directory
    if !args.staged_dir.join(".cheesly-verified.json").is_file() {
        return Err("staged directory missing .cheesly-verified.json marker".into());
    }

    // 2. Wait for parent Cheesly process to exit cleanly so executables are unlocked
    wait_for_pid_exit(args.parent_pid, Duration::from_secs(20));

    // 3. Optional Windows Authenticode check on replacement executable before copying
    let staged_exe = args.staged_dir.join(&args.target_exe);
    if args.require_authenticode && staged_exe.is_file() {
        verify_authenticode(&staged_exe, true).map_err(|e| e.to_string())?;
    }

    // 4. Preserve existing application installation completely into backup_dir
    if args.backup_dir.exists() {
        fs::remove_dir_all(&args.backup_dir).map_err(|e| format!("cleanup backup failed: {e}"))?;
    }
    fs::create_dir_all(&args.backup_dir).map_err(|e| format!("create backup dir failed: {e}"))?;
    copy_dir_recursive(&args.app_dir, &args.backup_dir, true)
        .map_err(|e| format!("failed to back up existing installation: {e}"))?;

    // 5. Install verified replacement files into app_dir (retries briefly if Windows AV holds lock)
    if let Err(install_err) = install_with_retry(&args.staged_dir, &args.app_dir) {
        let _ = restore_backup(&args.backup_dir, &args.app_dir);
        let msg = format!(
            "Installation of v{} failed ({install_err}); automatically restored previous installation.",
            args.new_version
        );
        let _ = write_notice(&args.rollback_notice_file, &msg);
        let _ = launch_app(&args.app_dir.join(&args.target_exe), None);
        return Err(msg);
    }

    // 6. Launch updated application with health handshake arguments
    let _ = fs::remove_file(&args.handshake_file);
    let target_path = args.app_dir.join(&args.target_exe);
    let mut child = match launch_app(
        &target_path,
        Some((&args.handshake_file, &args.handshake_nonce)),
    ) {
        Ok(c) => c,
        Err(launch_err) => {
            let _ = restore_backup(&args.backup_dir, &args.app_dir);
            let msg = format!(
                "Updated v{} failed to launch ({launch_err}); automatically rolled back to previous version.",
                args.new_version
            );
            let _ = write_notice(&args.rollback_notice_file, &msg);
            let _ = launch_app(&target_path, None);
            return Err(msg);
        }
    };

    // 7. Verify successful startup through health handshake ACK
    let expected_ack = format!("OK:{}", args.handshake_nonce);
    let deadline = Instant::now() + Duration::from_secs(args.handshake_timeout_secs.max(3));
    let mut handshake_ok = false;

    while Instant::now() < deadline {
        if let Ok(content) = fs::read_to_string(&args.handshake_file) {
            if content.trim() == expected_ack {
                handshake_ok = true;
                break;
            }
        }
        if let Ok(Some(exit_status)) = child.try_wait() {
            // Check once more if handshake was written right before exit (e.g. headless test binary)
            if let Ok(content) = fs::read_to_string(&args.handshake_file) {
                if content.trim() == expected_ack {
                    handshake_ok = true;
                }
            }
            if !handshake_ok {
                eprintln!("[cheesly-updater] New binary exited prematurely with {exit_status}");
            }
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }

    let _ = fs::remove_file(&args.handshake_file);

    if handshake_ok {
        // Success! Clean up staged marker/files
        let _ = fs::remove_dir_all(&args.staged_dir);
        return Ok(());
    }

    // 8. Automatic rollback on failed startup / missing handshake!
    let _ = child.kill();
    let _ = child.wait();
    thread::sleep(Duration::from_millis(300));

    restore_backup(&args.backup_dir, &args.app_dir)
        .map_err(|e| format!("rollback restore failed: {e}"))?;

    let msg = format!(
        "Update v{} failed startup health handshake; automatically rolled back to previous working installation.",
        args.new_version
    );
    let _ = write_notice(&args.rollback_notice_file, &msg);
    let _ = launch_app(&target_path, None);
    Ok(())
}

fn install_with_retry(staged_dir: &Path, app_dir: &Path) -> Result<(), String> {
    let mut last_err = String::new();
    for _ in 0..8 {
        match copy_dir_recursive(staged_dir, app_dir, false) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = e;
                thread::sleep(Duration::from_millis(250));
            }
        }
    }
    Err(last_err)
}

fn restore_backup(backup_dir: &Path, app_dir: &Path) -> Result<(), String> {
    for _ in 0..8 {
        if copy_dir_recursive(backup_dir, app_dir, false).is_ok() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(250));
    }
    copy_dir_recursive(backup_dir, app_dir, false)
}

fn copy_dir_recursive(src: &Path, dst: &Path, skip_hidden_markers: bool) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(src).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".cheesly-verified.json" && !skip_hidden_markers {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        let ft = entry.file_type().map_err(|e| e.to_string())?;
        if ft.is_dir() {
            copy_dir_recursive(&from, &to, skip_hidden_markers)?;
        } else if ft.is_file() {
            fs::copy(&from, &to)
                .map_err(|e| format!("copy {} -> {} failed: {e}", from.display(), to.display()))?;
        }
    }
    Ok(())
}

fn launch_app(exe_path: &Path, handshake: Option<(&Path, &str)>) -> Result<Child, String> {
    let mut cmd = Command::new(exe_path);
    if let Some((file, nonce)) = handshake {
        cmd.arg("--post-update-handshake")
            .arg(file)
            .arg("--handshake-nonce")
            .arg(nonce);
    }
    cmd.spawn()
        .map_err(|e| format!("spawn {} failed: {e}", exe_path.display()))
}

fn write_notice(path: &Path, msg: &str) -> std::io::Result<()> {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p)?;
    }
    fs::write(path, msg)
}

#[cfg(windows)]
fn wait_for_pid_exit(pid: u32, timeout: Duration) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
    };

    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if !handle.is_null() {
            let _ = WaitForSingleObject(handle, timeout.as_millis().min(u32::MAX as u128) as u32);
            CloseHandle(handle);
        }
    }
    // Small extra grace delay for OS handle release
    thread::sleep(Duration::from_millis(200));
}

#[cfg(not(windows))]
fn wait_for_pid_exit(pid: u32, timeout: Duration) {
    let start = Instant::now();
    let proc_path = PathBuf::from(format!("/proc/{pid}"));
    while start.elapsed() < timeout {
        if !proc_path.exists() {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    thread::sleep(Duration::from_millis(150));
}
