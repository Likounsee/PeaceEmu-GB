//! Run Blargg-style serial-output test ROMs without redistributing their binaries.
//!
//! Usage: cargo run --release --example blargg_suite -- <rom-directory> [instruction-budget]
use peaceemu_gb_core::{GameBoy, ModelSelection};
use std::{error::Error, fs, path::{Path, PathBuf}};

const DEFAULT_INSTRUCTION_BUDGET: u64 = 10_000_000;
const MAX_CAPTURED_OUTPUT: usize = 1024 * 1024;

fn collect_roms(root: &Path, output: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            collect_roms(&path, output)?;
        } else if kind.is_file()
            && path.extension().is_some_and(|ext| {
                let ext = ext.to_string_lossy();
                ext.eq_ignore_ascii_case("gb") || ext.eq_ignore_ascii_case("gbc")
            })
        {
            output.push(path);
        }
    }
    Ok(())
}

fn run_rom(path: &Path, instruction_budget: u64) -> Result<bool, Box<dyn Error>> {
    let rom = fs::read(path)?;
    let mut machine = GameBoy::from_rom(rom, ModelSelection::Auto)?;
    let mut output = Vec::new();

    for _ in 0..instruction_budget {
        machine.step()?;
        while let Some(byte) = machine.take_serial_output_byte() {
            if output.len() < MAX_CAPTURED_OUTPUT {
                output.push(byte);
            }
        }

        if output.windows(6).any(|window| window == b"Passed") {
            println!("PASS  {}", path.display());
            print!("{}", String::from_utf8_lossy(&output));
            return Ok(true);
        }
        if output.windows(6).any(|window| window == b"Failed") {
            println!("FAIL  {}", path.display());
            print!("{}", String::from_utf8_lossy(&output));
            return Ok(false);
        }
    }

    println!("TIMEOUT  {}", path.display());
    if !output.is_empty() {
        print!("{}", String::from_utf8_lossy(&output));
    }
    Ok(false)
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let Some(root) = args.next().map(PathBuf::from) else {
        return Err("usage: blargg_suite <rom-directory> [instruction-budget]".into());
    };
    let instruction_budget = args
        .next()
        .map(|value| value.to_string_lossy().parse::<u64>())
        .transpose()?
        .unwrap_or(DEFAULT_INSTRUCTION_BUDGET);
    if instruction_budget == 0 {
        return Err("instruction budget must be greater than zero".into());
    }

    let mut roms = Vec::new();
    collect_roms(&root, &mut roms)?;
    roms.sort();
    if roms.is_empty() {
        return Err(format!("no .gb or .gbc ROMs found under {}", root.display()).into());
    }

    let mut passed = 0usize;
    for path in &roms {
        match run_rom(path, instruction_budget) {
            Ok(true) => passed += 1,
            Ok(false) => {}
            Err(error) => {
                eprintln!("ERROR  {}: {error}", path.display());
            }
        }
    }

    let failed = roms.len() - passed;
    println!("Blargg-style serial suite: {passed}/{} passed, {failed} failed or timed out", roms.len());
    if failed != 0 {
        return Err(format!("{failed} test ROM(s) did not pass").into());
    }
    Ok(())
}
