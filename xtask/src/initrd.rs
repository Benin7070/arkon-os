use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{Arch, cargo_bin, run_step};

const USER_APPS: &[&str] = &[
    "hello", "sysprobe", "init", "echo_srv", "echo_cli", "fs_srv", "net_srv", "fstest", "nettest",
    "ash", "text",
];

fn user_rustflags(linker_script: Option<&Path>) -> String {
    let mut flags = "-C code-model=small -C relocation-model=static".to_string();
    if let Some(ld) = linker_script {
        flags.push_str(&format!(" -C link-arg=-T{}", ld.display()));
    }
    flags
}

pub fn clippy_user_workspace(root: &Path) -> Result<(), String> {
    let user_dir = root.join("user");
    let cargo = cargo_bin();
    let target_dir = root.join("target").join("user");

    run_step(
        Command::new(&cargo)
            .current_dir(&user_dir)
            .args(["fmt", "--all", "--check"]),
        "user cargo fmt --check",
    )?;

    run_step(
        Command::new(&cargo)
            .current_dir(&user_dir)
            .env(
                "CARGO_TARGET_X86_64_UNKNOWN_NONE_RUSTFLAGS",
                user_rustflags(None),
            )
            .args([
                "clippy",
                "--workspace",
                "--target",
                Arch::X86_64.target_triple(),
                "--target-dir",
                target_dir.to_str().ok_or("invalid user target path")?,
                "--",
                "-D",
                "warnings",
            ]),
        "user clippy (x86_64)",
    )
}

pub fn build_and_pack_initrd(
    root: &Path,
    esp_boot_dir: &Path,
    arch: Arch,
    release: bool,
) -> Result<(), String> {
    let user_dir = root.join("user");
    let cargo = cargo_bin();
    let target = arch.target_triple();
    let target_dir = root.join("target").join("user");
    let linker_script = user_dir
        .join("sdk")
        .join("linker")
        .join(format!("{}.ld", arch.name()));
    if !linker_script.exists() {
        return Err(format!(
            "missing user linker script at {}",
            linker_script.display()
        ));
    }

    let mut build_cmd = Command::new(&cargo);
    build_cmd
        .current_dir(&user_dir)
        .env(
            "CARGO_TARGET_X86_64_UNKNOWN_NONE_RUSTFLAGS",
            user_rustflags(Some(&linker_script)),
        )
        .args([
            "build",
            "--workspace",
            "--bins",
            "--target",
            target,
            "--target-dir",
            target_dir.to_str().ok_or("invalid user target path")?,
        ]);
    if release {
        build_cmd.arg("--release");
    }
    run_step(
        &mut build_cmd,
        &format!("user apps build ({})", arch.name()),
    )?;

    let profile = if release { "release" } else { "debug" };
    let bin_dir = target_dir.join(target).join(profile);

    let mut archive = Vec::new();
    for &app in USER_APPS {
        let bin_path: PathBuf = bin_dir.join(app);
        let data = fs::read(&bin_path)
            .map_err(|e| format!("read user ELF {}: {e}", bin_path.display()))?;
        append_ustar_entry(&mut archive, app, &data)?;
    }
    // Standard 1024-byte zero trailer marking end of tar archive.
    archive.extend_from_slice(&[0u8; 1024]);

    let initrd_path = esp_boot_dir.join("initrd.tar");
    fs::write(&initrd_path, &archive)
        .map_err(|e| format!("write initrd {}: {e}", initrd_path.display()))?;

    Ok(())
}

fn append_ustar_entry(archive: &mut Vec<u8>, name: &str, data: &[u8]) -> Result<(), String> {
    if name.len() > 99 {
        return Err(format!("initrd filename too long: {name}"));
    }

    let mut hdr = [0u8; 512];
    hdr[..name.len()].copy_from_slice(name.as_bytes());
    write_octal(&mut hdr[100..108], 0o100755, 7);
    write_octal(&mut hdr[108..116], 0, 7);
    write_octal(&mut hdr[116..124], 0, 7);
    write_octal(&mut hdr[124..136], data.len() as u64, 11);
    write_octal(&mut hdr[136..148], 0, 11);
    hdr[148..156].fill(b' ');
    hdr[156] = b'0';
    hdr[257..263].copy_from_slice(b"ustar\0");
    hdr[263..265].copy_from_slice(b"00");

    let sum: u32 = hdr.iter().map(|&b| b as u32).sum();
    write_octal(&mut hdr[148..154], sum as u64, 6);
    hdr[154] = 0;
    hdr[155] = b' ';

    archive.extend_from_slice(&hdr);
    archive.extend_from_slice(data);
    let rem = data.len() % 512;
    if rem != 0 {
        archive.resize(archive.len() + (512 - rem), 0);
    }
    Ok(())
}

fn write_octal(dst: &mut [u8], mut val: u64, digits: usize) {
    dst.fill(b'0');
    for i in (0..digits).rev() {
        dst[i] = b'0' + (val & 7) as u8;
        val >>= 3;
    }
    if digits < dst.len() {
        dst[digits] = 0;
    }
}
