mod initrd;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const OVMF_BIOS: &str = "/usr/share/ovmf/OVMF.fd";
const LIMINE_REPO: &str = "https://github.com/limine-bootloader/limine.git";
const LIMINE_BRANCH: &str = "v11.x-binary";

/// Architecture-independent crates that must build on every target and pass host tests.
const CORE_CRATES: &[&str] = &[
    "hal",
    "mm",
    "sched",
    "ipc",
    "elf",
    "fs",
    "net",
    "pci",
    "fb_console",
    "ps2",
    "virtio_blk",
    "virtio_net",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Arch {
    X86_64,
    Aarch64,
}

impl Arch {
    fn parse(s: &str) -> Result<Self, String> {
        match s {
            "x86_64" => Ok(Self::X86_64),
            "aarch64" => Ok(Self::Aarch64),
            other => Err(format!("unsupported architecture: {other}")),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64",
            Self::Aarch64 => "aarch64",
        }
    }

    fn target_triple(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64-unknown-none",
            Self::Aarch64 => "aarch64-unknown-none",
        }
    }

    fn limine_efi(self) -> &'static str {
        match self {
            Self::X86_64 => "BOOTX64.EFI",
            Self::Aarch64 => "BOOTAA64.EFI",
        }
    }

    fn qemu_bin(self) -> &'static str {
        match self {
            Self::X86_64 => "qemu-system-x86_64",
            Self::Aarch64 => "qemu-system-aarch64",
        }
    }
}

struct Options {
    arch: Arch,
    release: bool,
    headless: bool,
    gdb: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            arch: Arch::X86_64,
            release: false,
            headless: false,
            gdb: false,
        }
    }
}

fn main() -> ExitCode {
    let mut args = env::args().skip(1);
    let Some(subcmd) = args.next() else {
        print_usage();
        return ExitCode::FAILURE;
    };

    if matches!(subcmd.as_str(), "-h" | "--help") {
        print_usage();
        return ExitCode::SUCCESS;
    }

    let mut opts = Options::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--arch" => {
                let Some(val) = args.next() else {
                    eprintln!("Missing value for --arch");
                    return ExitCode::FAILURE;
                };
                match Arch::parse(&val) {
                    Ok(arch) => opts.arch = arch,
                    Err(err) => {
                        eprintln!("{err}");
                        return ExitCode::FAILURE;
                    }
                }
            }
            "--release" => opts.release = true,
            "--headless" => opts.headless = true,
            "--gdb" => opts.gdb = true,
            "-h" | "--help" => {
                print_usage();
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("Unknown option: {other}");
                print_usage();
                return ExitCode::FAILURE;
            }
        }
    }

    let root = workspace_root();
    let res = match subcmd.as_str() {
        "check" => cmd_check(&root),
        "build" => cmd_build(&root, opts.arch, opts.release).map(|_| ()),
        "run" => cmd_run(&root, &opts),
        "dev" => cmd_dev(&root, &opts),
        _ => {
            eprintln!("Unknown subcommand: {subcmd}");
            print_usage();
            return ExitCode::FAILURE;
        }
    };

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("xtask error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn print_usage() {
    eprintln!(
        "Usage: cargo xtask <command> [options]\n\
         \n\
         Commands:\n\
         \x20 check              Run fmt, host tests, cross-arch core checks, and kernel build\n\
         \x20 build [options]    Build kernel and stage Limine ESP directory\n\
         \x20 run [options]      Build and boot in QEMU\n\
         \x20 dev [options]      Boot live in QEMU and auto-rebuild/reboot on file changes\n\
         \n\
         Options:\n\
         \x20 --arch <arch>      Target architecture: x86_64 (default) or aarch64\n\
         \x20 --release          Build in release mode\n\
         \x20 --headless         Run QEMU without display, routing serial to stdout\n\
         \x20 --gdb              Start QEMU paused with GDB server on :1234"
    );
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask has workspace root parent")
        .to_path_buf()
}

fn cargo_bin() -> String {
    env::var("CARGO").unwrap_or_else(|_| "cargo".to_string())
}

fn run_step(cmd: &mut Command, label: &str) -> Result<(), String> {
    let status = cmd
        .status()
        .map_err(|e| format!("failed to launch {label}: {e}"))?;
    if !status.success() {
        return Err(format!("{label} failed with status {status}"));
    }
    Ok(())
}

fn package_args<'a>(pkgs: &'a [&'a str]) -> Vec<&'a str> {
    let mut args = Vec::with_capacity(pkgs.len() * 2);
    for pkg in pkgs {
        args.push("-p");
        args.push(pkg);
    }
    args
}

fn cmd_check(root: &Path) -> Result<(), String> {
    let cargo = cargo_bin();

    run_step(
        Command::new(&cargo)
            .current_dir(root)
            .args(["fmt", "--all", "--check"]),
        "cargo fmt --check",
    )?;

    let mut host_pkgs = vec!["xtask"];
    host_pkgs.extend_from_slice(CORE_CRATES);
    if env::consts::ARCH == "x86_64" {
        host_pkgs.push("arch_x86_64");
    }
    let pkg_flags = package_args(&host_pkgs);

    run_step(
        Command::new(&cargo)
            .current_dir(root)
            .arg("test")
            .args(&pkg_flags),
        "host tests",
    )?;

    run_step(
        Command::new(&cargo)
            .current_dir(root)
            .arg("clippy")
            .args(&pkg_flags)
            .args(["--all-targets", "--", "-D", "warnings"]),
        "host clippy",
    )?;

    let tests_manifest = root.join("tests/Cargo.toml");
    if tests_manifest.exists() {
        run_step(
            Command::new(&cargo).current_dir(root).args([
                "fmt",
                "--manifest-path",
                "tests/Cargo.toml",
                "--check",
            ]),
            "external tests fmt",
        )?;
        run_step(
            Command::new(&cargo).current_dir(root).args([
                "test",
                "--manifest-path",
                "tests/Cargo.toml",
            ]),
            "external tests",
        )?;
        run_step(
            Command::new(&cargo).current_dir(root).args([
                "clippy",
                "--manifest-path",
                "tests/Cargo.toml",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ]),
            "external tests clippy",
        )?;
    }

    let core_flags = package_args(CORE_CRATES);
    for arch in [Arch::X86_64, Arch::Aarch64] {
        run_step(
            Command::new(&cargo)
                .current_dir(root)
                .arg("clippy")
                .args(&core_flags)
                .args(["--target", arch.target_triple(), "--", "-D", "warnings"]),
            &format!("core clippy ({})", arch.name()),
        )?;
    }

    run_step(
        Command::new(&cargo).current_dir(root).args([
            "clippy",
            "-p",
            "arch_x86_64",
            "-p",
            "kernel",
            "--target",
            Arch::X86_64.target_triple(),
            "--",
            "-D",
            "warnings",
        ]),
        "kernel clippy (x86_64)",
    )?;

    run_step(
        Command::new(&cargo).current_dir(root).args([
            "build",
            "-p",
            "kernel",
            "--target",
            Arch::X86_64.target_triple(),
        ]),
        "kernel build (x86_64)",
    )?;

    initrd::clippy_user_workspace(root)?;

    Ok(())
}

fn ensure_limine_efi(root: &Path, arch: Arch) -> Result<PathBuf, String> {
    let limine_dir = root.join("third_party").join("limine");
    let efi_path = limine_dir.join(arch.limine_efi());
    if efi_path.exists() {
        return Ok(efi_path);
    }

    if let Some(parent) = limine_dir.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create third_party dir: {e}"))?;
    }

    if !limine_dir.exists() {
        run_step(
            Command::new("git").current_dir(root).args([
                "clone",
                "--branch",
                LIMINE_BRANCH,
                "--depth",
                "1",
                LIMINE_REPO,
                limine_dir.to_str().ok_or("invalid limine path")?,
            ]),
            "git clone limine",
        )?;
    }

    if !efi_path.exists() {
        return Err(format!(
            "missing Limine EFI binary at {}",
            efi_path.display()
        ));
    }
    Ok(efi_path)
}

fn cmd_build(root: &Path, arch: Arch, release: bool) -> Result<PathBuf, String> {
    if arch == Arch::Aarch64 {
        return Err("aarch64 kernel platform crate is not implemented yet".to_string());
    }

    let cargo = cargo_bin();
    let target = arch.target_triple();
    let mut build_cmd = Command::new(&cargo);
    build_cmd
        .current_dir(root)
        .args(["build", "-p", "kernel", "--target", target]);
    if release {
        build_cmd.arg("--release");
    }
    run_step(&mut build_cmd, &format!("kernel build ({})", arch.name()))?;

    let profile = if release { "release" } else { "debug" };
    let kernel_elf = root
        .join("target")
        .join(target)
        .join(profile)
        .join("kernel");
    if !kernel_elf.exists() {
        return Err(format!(
            "kernel binary not found at {}",
            kernel_elf.display()
        ));
    }

    let limine_efi = ensure_limine_efi(root, arch)?;
    let limine_conf = root.join("boot").join("limine.conf");

    let esp_dir = root.join("target").join("esp").join(arch.name());
    let efi_boot_dir = esp_dir.join("EFI").join("BOOT");
    let boot_limine_dir = esp_dir.join("boot").join("limine");

    fs::create_dir_all(&efi_boot_dir).map_err(|e| format!("create EFI/BOOT: {e}"))?;
    fs::create_dir_all(&boot_limine_dir).map_err(|e| format!("create boot/limine: {e}"))?;

    fs::copy(&limine_efi, efi_boot_dir.join(arch.limine_efi()))
        .map_err(|e| format!("copy {}: {e}", arch.limine_efi()))?;
    fs::copy(&limine_conf, boot_limine_dir.join("limine.conf"))
        .map_err(|e| format!("copy limine.conf: {e}"))?;
    fs::copy(&kernel_elf, esp_dir.join("boot").join("kernel.elf"))
        .map_err(|e| format!("copy kernel.elf: {e}"))?;

    initrd::build_and_pack_initrd(root, &esp_dir.join("boot"), arch, release)?;

    Ok(esp_dir)
}

struct QemuGuard(Option<Child>);

impl QemuGuard {
    fn stop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn poll_exited(&mut self) -> Option<std::process::ExitStatus> {
        let child = self.0.as_mut()?;
        match child.try_wait() {
            Ok(Some(status)) => {
                self.0 = None;
                Some(status)
            }
            _ => None,
        }
    }
}

impl Drop for QemuGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

fn ensure_virtio_disk(root: &Path) -> Result<PathBuf, String> {
    let disk_path = root.join("target").join("virtio-disk.img");
    if !disk_path.exists() {
        if let Some(parent) = disk_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create target dir: {e}"))?;
        }
        // 512 KiB (1024 sectors) clean scratch raw disk image for VirtIO-Blk.
        let mut buf = vec![0u8; 512 * 1024];
        buf[..9].copy_from_slice(b"ARKONDISK");
        fs::write(&disk_path, &buf).map_err(|e| format!("create virtio-disk.img: {e}"))?;
    }
    Ok(disk_path)
}

fn spawn_qemu(root: &Path, esp_dir: &Path, opts: &Options) -> Result<Child, String> {
    if !Path::new(OVMF_BIOS).exists() {
        return Err(format!("OVMF firmware not found at {OVMF_BIOS}"));
    }
    let disk_path = ensure_virtio_disk(root)?;

    let mut qemu = Command::new(opts.arch.qemu_bin());
    qemu.current_dir(root)
        .args(["-machine", "q35"])
        .args(["-smp", "2"])
        .args(["-m", "256M"])
        .args(["-bios", OVMF_BIOS])
        .args([
            "-drive",
            &format!("format=raw,file=fat:rw:{}", esp_dir.display()),
        ])
        .args([
            "-drive",
            &format!("if=none,id=vd0,format=raw,file={}", disk_path.display()),
        ])
        .args(["-device", "virtio-blk-pci,drive=vd0"])
        .args(["-netdev", "user,id=net0"])
        .args(["-device", "virtio-net-pci,netdev=net0"])
        .arg("-no-reboot");

    if opts.headless {
        qemu.args([
            "-display",
            "none",
            "-chardev",
            "file,id=ser0,path=/dev/stdout",
            "-serial",
            "chardev:ser0",
        ]);
    } else {
        qemu.args(["-serial", "mon:stdio"]);
    }
    if opts.gdb {
        qemu.args(["-s", "-S"]);
    }

    qemu.spawn()
        .map_err(|e| format!("failed to launch {}: {e}", opts.arch.qemu_bin()))
}

fn cmd_run(root: &Path, opts: &Options) -> Result<(), String> {
    let esp_dir = cmd_build(root, opts.arch, opts.release)?;
    let mut child = spawn_qemu(root, &esp_dir, opts)?;
    let status = child
        .wait()
        .map_err(|e| format!("failed waiting on {}: {e}", opts.arch.qemu_bin()))?;
    if !status.success() {
        return Err(format!(
            "{} exited with status {status}",
            opts.arch.qemu_bin()
        ));
    }
    Ok(())
}

fn watch_fingerprint(root: &Path) -> (u64, SystemTime) {
    fn walk(path: &Path, count: &mut u64, newest: &mut SystemTime) {
        let Ok(meta) = fs::metadata(path) else {
            return;
        };
        if meta.is_file() {
            *count += 1;
            if let Ok(mtime) = meta.modified()
                && mtime > *newest
            {
                *newest = mtime;
            }
            return;
        }
        if meta.is_dir()
            && let Ok(entries) = fs::read_dir(path)
        {
            for entry in entries.flatten() {
                walk(&entry.path(), count, newest);
            }
        }
    }

    let mut count = 0u64;
    let mut newest = UNIX_EPOCH;
    for rel in ["Cargo.toml", "boot", "crates", "kernel", "user"] {
        walk(&root.join(rel), &mut count, &mut newest);
    }
    (count, newest)
}

fn cmd_dev(root: &Path, opts: &Options) -> Result<(), String> {
    let mut qemu = QemuGuard(None);
    let mut last_fp = watch_fingerprint(root);

    eprintln!("[dev] initial build...");
    match cmd_build(root, opts.arch, opts.release) {
        Ok(esp_dir) => {
            qemu.0 = Some(spawn_qemu(root, &esp_dir, opts)?);
        }
        Err(err) => {
            eprintln!("[dev] initial build failed: {err}");
            eprintln!("[dev] watching for changes...");
        }
    }

    loop {
        thread::sleep(Duration::from_millis(350));

        if let Some(status) = qemu.poll_exited() {
            eprintln!("[dev] QEMU exited ({status}); waiting for file changes (Ctrl-C to quit)...");
        }

        let fp = watch_fingerprint(root);
        if fp == last_fp {
            continue;
        }
        last_fp = fp;

        eprintln!("\n[dev] change detected -> rebuilding...");
        match cmd_build(root, opts.arch, opts.release) {
            Ok(esp_dir) => {
                qemu.stop();
                eprintln!("[dev] restarting QEMU with updated build...");
                qemu.0 = Some(spawn_qemu(root, &esp_dir, opts)?);
            }
            Err(err) => {
                eprintln!("[dev] build failed (keeping existing VM running): {err}");
            }
        }
    }
}
