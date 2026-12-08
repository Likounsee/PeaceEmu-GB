//! Run Blargg-style serial-output test ROMs without redistributing third-party binaries.
//!
//! Usage:
//! cargo run --release --manifest-path PeaceEmu-GB/gb/Cargo.toml --example blargg_suite -- <rom-directory> [instruction-budget] [--model auto|dmg|cgb|cgb-compat|gba] [--boot-rom <path>]
use peaceemu_gb_core::{GameBoy, ModelSelection};
use std::{
    error::Error,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

const DEFAULT_INSTRUCTION_BUDGET: u64 = 10_000_000;
const MAX_CAPTURED_OUTPUT: usize = 1024 * 1024;

#[derive(Debug)]
struct Config {
    root: PathBuf,
    instruction_budget: u64,
    model: ModelSelection,
    boot_rom_path: Option<PathBuf>,
}

fn parse_model(value: &str) -> Result<ModelSelection, String> {
    match value {
        "auto" => Ok(ModelSelection::Auto),
        "dmg" => Ok(ModelSelection::Dmg),
        "cgb" => Ok(ModelSelection::Cgb),
        "cgb-compat" => Ok(ModelSelection::CgbCompatibility),
        "gba" => Ok(ModelSelection::GbaCompatibility),
        _ => Err(format!("unknown model '{value}'; use auto, dmg, cgb, cgb-compat or gba")),
    }
}

fn parse_args(args: impl IntoIterator<Item = OsString>) -> Result<Config, String> {
    let mut args = args.into_iter();
    let root = args.next().map(PathBuf::from)
        .ok_or("usage: blargg_suite <rom-directory> [instruction-budget] [--model auto|dmg|cgb|cgb-compat|gba] [--boot-rom <path>]")?;
    let mut instruction_budget = DEFAULT_INSTRUCTION_BUDGET;
    let mut budget_was_set = false;
    let mut model = ModelSelection::Auto;
    let mut boot_rom_path = None;

    while let Some(argument) = args.next() {
        let argument = argument.to_string_lossy();
        match argument.as_ref() {
            "--model" => {
                let value = args.next().ok_or("--model requires a value")?;
                model = parse_model(&value.to_string_lossy())?;
            }
            "--boot-rom" => {
                let value = args.next().ok_or("--boot-rom requires a path")?;
                boot_rom_path = Some(PathBuf::from(value));
            }
            value if value.starts_with("--model=") => {
                model = parse_model(&value["--model=".len()..])?;
            }
            value if !value.starts_with('-') && !budget_was_set => {
                instruction_budget = value.parse::<u64>()
                    .map_err(|error| format!("invalid instruction budget '{value}': {error}"))?;
                budget_was_set = true;
            }
            _ => return Err(format!("unexpected argument '{argument}'")),
        }
    }

    if instruction_budget == 0 {
        return Err("instruction budget must be greater than zero".into());
    }
    if model == ModelSelection::GbaCompatibility && boot_rom_path.is_some() {
        return Err("--boot-rom accepts only DMG/CGB boot ROMs; GBA BIOS execution is not implemented".into());
    }

    Ok(Config { root, instruction_budget, model, boot_rom_path })
}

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

fn contains_new_marker(output: &[u8], previous_len: usize, marker: &[u8]) -> bool {
    if marker.is_empty() || previous_len > output.len() || output.len() == previous_len {
        return false;
    }
    let search_start = previous_len.saturating_sub(marker.len() - 1);
    output[search_start..]
        .windows(marker.len())
        .any(|window| window == marker)
}

fn run_rom(
    path: &Path,
    instruction_budget: u64,
    model: ModelSelection,
    boot_rom: Option<&[u8]>,
) -> Result<bool, Box<dyn Error>> {
    let rom = fs::read(path)?;
    let mut machine = match boot_rom {
        Some(boot_rom) => GameBoy::from_rom_with_boot_rom(rom, model, boot_rom.to_vec())?,
        None => GameBoy::from_rom(rom, model)?,
    };
    let mut output = Vec::new();

    for _ in 0..instruction_budget {
        machine.step()?;
        let previous_output_len = output.len();
        while let Some(byte) = machine.take_serial_output_byte() {
            if output.len() < MAX_CAPTURED_OUTPUT {
                output.push(byte);
            }
        }

        // Scan only the new serial bytes plus the marker overlap. Re-scanning
        // the complete output on every CPU instruction becomes quadratic.
        if contains_new_marker(&output, previous_output_len, b"Failed") {
            println!("FAIL  {}", path.display());
            print!("{}", String::from_utf8_lossy(&output));
            return Ok(false);
        }
        if contains_new_marker(&output, previous_output_len, b"Passed") {
            println!("PASS  {}", path.display());
            print!("{}", String::from_utf8_lossy(&output));
            return Ok(true);
        }
    }

    println!("TIMEOUT  {} (PC={:04X})", path.display(), machine.cpu().pc);
    if !output.is_empty() {
        print!("{}", String::from_utf8_lossy(&output));
    }
    Ok(false)
}

fn main() -> Result<(), Box<dyn Error>> {
    let config = parse_args(std::env::args_os().skip(1))?;
    let boot_rom = config.boot_rom_path.as_ref()
        .map(fs::read)
        .transpose()?;
    let mut roms = Vec::new();
    collect_roms(&config.root, &mut roms)?;
    roms.sort();
    if roms.is_empty() {
        return Err(format!("no .gb or .gbc ROMs found under {}", config.root.display()).into());
    }

    let mut passed = 0usize;
    for path in &roms {
        match run_rom(path, config.instruction_budget, config.model, boot_rom.as_deref()) {
            Ok(true) => passed += 1,
            Ok(false) => {}
            Err(error) => {
                eprintln!("ERROR  {}: {error}", path.display());
            }
        }
    }

    let failed = roms.len() - passed;
    println!(
        "Blargg-style serial suite: {passed}/{} passed, {failed} failed or timed out (model: {:?})",
        roms.len(), config.model
    );
    if failed != 0 {
        return Err(format!("{failed} test ROM(s) did not pass").into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_argument_selects_each_supported_hardware_family() {
        assert_eq!(parse_model("auto").unwrap(), ModelSelection::Auto);
        assert_eq!(parse_model("dmg").unwrap(), ModelSelection::Dmg);
        assert_eq!(parse_model("cgb").unwrap(), ModelSelection::Cgb);
        assert_eq!(parse_model("cgb-compat").unwrap(), ModelSelection::CgbCompatibility);
        assert_eq!(parse_model("gba").unwrap(), ModelSelection::GbaCompatibility);
        assert!(parse_model("invalid").is_err());
    }

    #[test]
    fn boot_rom_is_rejected_for_gba_legacy_profile() {
        let args = ["roms", "--model", "gba", "--boot-rom", "gba_bios.bin"]
            .into_iter().map(OsString::from);
        assert!(parse_args(args).unwrap_err().contains("GBA BIOS execution is not implemented"));
    }

    #[test]
    fn serial_marker_detection_handles_chunk_boundaries_without_rescanning_old_output() {
        let output = b"prefixPas";
        assert!(!contains_new_marker(output, 0, b"Passed"));
        assert!(contains_new_marker(b"prefixPassed", 9, b"Passed"));
        assert!(!contains_new_marker(b"prefixPassed", 12, b"Passed"));
    }

    #[test]
    fn zero_instruction_budget_is_rejected() {
        let args = ["roms", "0"].into_iter().map(OsString::from);
        assert!(parse_args(args).unwrap_err().contains("greater than zero"));
    }

    #[test]
    fn model_and_boot_rom_arguments_are_parsed() {
        let args = ["roms", "500000", "--model", "dmg", "--boot-rom", "dmg.bin"]
            .into_iter().map(OsString::from);
        let config = parse_args(args).unwrap();
        assert_eq!(config.instruction_budget, 500_000);
        assert_eq!(config.model, ModelSelection::Dmg);
        assert_eq!(config.boot_rom_path, Some(PathBuf::from("dmg.bin")));
    }
}
