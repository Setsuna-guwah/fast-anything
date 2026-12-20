//! Nsight evidence for the original or currently enabled CUDA application.

use crate::backend::Lang;
use crate::state::Ctx;
use crate::util::{combined, output, tail};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Serialize)]
pub struct Capture {
    pub original: bool,
    pub report: PathBuf,
    pub summary: PathBuf,
    pub app_output: PathBuf,
}

fn nsys() -> Command {
    Command::new("nsys")
}

fn scratch(ctx: &Ctx, kind: &str) -> Result<PathBuf> {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let dir = ctx.fast.join("cuda").join(format!("{kind}-{stamp}-{}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub fn capture(root: &Path, original: bool) -> Result<Capture> {
    let ctx = Ctx::open(root)?;
    ensure!(
        ctx.state.lang == Lang::Cuda && !ctx.state.command.is_empty(),
        "scan the app with nvcc before capturing CUDA activity"
    );
    let version =
        output(nsys().arg("--version"), "Nsight Systems").context("install Nsight Systems and put nsys on PATH")?;
    ensure!(version.status.success(), "nsys --version failed: {}", tail(&combined(&version), 5));
    let (binary, args) = Lang::Cuda.bench_command(&ctx)?;
    let side = if original { "original" } else { "current" };
    let dir = scratch(&ctx, side)?;
    let report = dir.join("trace.nsys-rep");
    let mut profile = nsys();
    profile
        .args(["profile", "--trace=cuda,nvtx", "--sample=none", "--cpuctxsw=none", "--output"])
        .arg(dir.join("trace"))
        .arg(binary)
        .args(args)
        .current_dir(&ctx.root);
    if original {
        profile.env(crate::python::DISABLE_ENV, "1");
    } else {
        profile.env_remove(crate::python::DISABLE_ENV);
    }
    let ran = output(&mut profile, "Nsight Systems CUDA capture")?;
    let app_output = dir.join("app.log");
    fs::write(&app_output, combined(&ran))?;
    ensure!(
        ran.status.success() && report.is_file(),
        "Nsight did not produce a CUDA report. See {}",
        app_output.display()
    );
    let stats = output(
        nsys()
            .args(["stats", "--report", "cuda_api_sum,cuda_gpu_kern_sum,cuda_gpu_mem_time_sum", "--format", "csv"])
            .arg(&report)
            .current_dir(&dir),
        "Nsight Systems CUDA summary",
    )?;
    let summary = dir.join("summary.txt");
    fs::write(&summary, combined(&stats))?;
    ensure!(stats.status.success(), "Nsight could not summarize the CUDA capture. See {}", summary.display());
    Ok(Capture { original, report, summary, app_output })
}

#[derive(Serialize)]
pub struct DeviceModule {
    pub architecture: String,
    pub cubin: PathBuf,
    pub ptx: PathBuf,
}

fn valid_arch(arch: &str) -> bool {
    arch.strip_prefix("sm_").is_some_and(|id| {
        let digits = id.bytes().take_while(u8::is_ascii_digit).count();
        (2..=4).contains(&digits) && matches!(&id[digits..], "" | "a" | "f")
    })
}

fn stage(cmd: &mut Command, what: &str) -> Result<()> {
    let ran = output(cmd, what)?;
    ensure!(ran.status.success(), "{what} failed ({}):\n{}", ran.status, tail(&combined(&ran), 35));
    Ok(())
}

/// Compile an explicit no_std Rust device function and link it into a CUDA kernel wrapper.
/// The wrapper owns the kernel entry point and the application continues to choose its launch parameters.
pub fn build_device(root: &Path, rust: &Path, wrapper: &Path, architecture: &str) -> Result<DeviceModule> {
    ensure!(valid_arch(architecture), "give a CUDA GPU architecture such as sm_86");
    let ctx = Ctx::open(root)?;
    let rust = ctx.root.join(rust);
    let wrapper = ctx.root.join(wrapper);
    ensure!(
        rust.extension().is_some_and(|ext| ext == "rs") && rust.is_file(),
        "give an existing Rust .rs device source"
    );
    ensure!(
        wrapper.extension().is_some_and(|ext| ext == "cu") && wrapper.is_file(),
        "give an existing CUDA .cu kernel wrapper"
    );
    let dir = scratch(&ctx, "device")?;
    let ptx = dir.join("device.ptx");
    let device = dir.join("device-object.cubin");
    let entry = dir.join(if cfg!(windows) { "wrapper.obj" } else { "wrapper.o" });
    let cubin = dir.join("kernel.cubin");
    let arch = format!("-arch={architecture}");

    stage(
        Command::new("rustc")
            .current_dir(&ctx.root)
            .args([
                "--edition=2024",
                "--target=nvptx64-nvidia-cuda",
                "--crate-type=lib",
                "--emit=asm",
                "-C",
                "opt-level=3",
                "-C",
                "panic=abort",
            ])
            .arg(&rust)
            .arg("-o")
            .arg(&ptx),
        "Rust NVPTX compilation",
    )
    .context("compile a no_std Rust device source with the nvptx64-nvidia-cuda target installed")?;
    stage(
        Command::new("ptxas").current_dir(&ctx.root).arg(&arch).arg("-c").arg(&ptx).arg("-o").arg(&device),
        "CUDA device assembly",
    )?;
    stage(
        Command::new("nvcc").current_dir(&ctx.root).arg(&arch).arg("--device-c").arg(&wrapper).arg("-o").arg(&entry),
        "CUDA kernel wrapper compilation",
    )?;
    stage(
        Command::new("nvcc")
            .current_dir(&ctx.root)
            .arg(&arch)
            .args(["--device-link", "--cubin"])
            .arg(&entry)
            .arg(&device)
            .arg("-o")
            .arg(&cubin),
        "CUDA device link",
    )?;
    ensure!(fs::metadata(&cubin)?.len() > 0, "CUDA device link produced an empty module");
    Ok(DeviceModule { architecture: architecture.to_string(), cubin, ptx })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_target_architecture_is_a_single_nvcc_value() {
        for arch in ["sm_86", "sm_90a", "sm_100f"] {
            assert!(valid_arch(arch));
        }
        for arch in ["compute_86", "sm_", "sm_86 --cubin", "sm_86,sm_90", "sm_abc"] {
            assert!(!valid_arch(arch));
        }
    }
}
