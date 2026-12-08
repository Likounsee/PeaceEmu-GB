//! Run the Mooneye acceptance ROMs without redistributing third-party binaries.
//!
//! Usage:
//! cargo run --release --manifest-path PeaceEmu-GB/gb/Cargo.toml --example mooneye_suite -- <rom-directory> [instruction-budget] [--model auto|dmg|cgb|cgb-compat|gba] [--boot-rom <path>]
use peaceemu_gb_core::{GameBoy, ModelSelection};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

const DEFAULT_INSTRUCTION_BUDGET: u64 = 10_000_000;
const MAX_SERIAL_DIAGNOSTICS: usize = 4096;

#[derive(Debug)]
struct Config {
    root: PathBuf,
    instruction_budget: u64,
    model: ModelSelection,
    boot_rom_path: Option<PathBuf>,
}

#[derive(Debug)]
enum RomResult {
    Passed,
    TimedOut {
        pc: u16,
        registers: [u8; 7],
        serial_output: Vec<u8>,
    },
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
        .ok_or("usage: mooneye_suite <rom-directory> [instruction-budget] [--model auto|dmg|cgb|cgb-compat|gba] [--boot-rom <path>]")?;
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
            "--help" | "-h" => {
                return Err("usage: mooneye_suite <rom-directory> [instruction-budget] [--model auto|dmg|cgb|cgb-compat|gba] [--boot-rom <path>]".into());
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
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        // Do not follow symlinks: test trees may contain links or cycles.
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

fn is_mooneye_success(game: &GameBoy) -> bool {
    let cpu = game.cpu();
    (cpu.b, cpu.c, cpu.d, cpu.e, cpu.h, cpu.l) == (3, 5, 8, 13, 21, 34)
}

fn run_rom(
    path: &Path,
    instruction_budget: u64,
    model: ModelSelection,
    boot_rom: Option<&[u8]>,
) -> Result<RomResult, String> {
    let rom = std::fs::read(path).map_err(|error| format!("read failed: {error}"))?;
    let mut game = match boot_rom {
        Some(boot_rom) => GameBoy::from_rom_with_boot_rom(rom, model, boot_rom.to_vec()),
        None => GameBoy::from_rom(rom, model),
    }.map_err(|error| format!("machine initialization failed: {error}"))?;
    let mut serial_output = Vec::new();

    for executed in 0..instruction_budget {
        if is_mooneye_success(&game) {
            return Ok(RomResult::Passed);
        }
        game.step().map_err(|error| {
            format!("CPU fault after {executed} instructions at PC={:04X}: {error}", game.cpu().pc)
        })?;
        while let Some(byte) = game.take_serial_output_byte() {
            if serial_output.len() < MAX_SERIAL_DIAGNOSTICS {
                serial_output.push(byte);
            }
        }
        // Check after the final instruction too; otherwise a ROM that reaches
        // the success signature exactly at the budget boundary is misreported.
        if is_mooneye_success(&game) {
            return Ok(RomResult::Passed);
        }
    }

    let cpu = game.cpu();
    Ok(RomResult::TimedOut {
        pc: cpu.pc,
        registers: [cpu.a, cpu.b, cpu.c, cpu.d, cpu.e, cpu.h, cpu.l],
        serial_output,
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = parse_args(std::env::args_os().skip(1))?;
    let boot_rom = config.boot_rom_path.as_ref()
        .map(std::fs::read)
        .transpose()?;
    let mut roms = Vec::new();
    collect_roms(&config.root, &mut roms)?;
    roms.sort();

    if roms.is_empty() {
        return Err(format!("no .gb/.gbc test ROMs found under {}", config.root.display()).into());
    }

    let mut passed = 0usize;
    let mut failed = 0usize;
    for path in &roms {
        match run_rom(path, config.instruction_budget, config.model, boot_rom.as_deref()) {
            Ok(RomResult::Passed) => {
                passed += 1;
                println!("PASS    {}", path.display());
            }
            Ok(RomResult::TimedOut { pc, registers, serial_output }) => {
                failed += 1;
                println!(
                    "TIMEOUT {} (PC={pc:04X}, A={:02X} B={:02X} C={:02X} D={:02X} E={:02X} H={:02X} L={:02X})",
                    path.display(), registers[0], registers[1], registers[2],
                    registers[3], registers[4], registers[5], registers[6]
                );
                if !serial_output.is_empty() {
                    println!("        serial: {}", String::from_utf8_lossy(&serial_output));
                }
            }
            Err(error) => {
                failed += 1;
                println!("FAIL    {}: {error}", path.display());
            }
        }
    }

    println!(
        "Mooneye result: {passed}/{} passed, {failed} failed (model: {:?}, budget: {} instructions/ROM)",
        roms.len(), config.model, config.instruction_budget
    );
    if failed != 0 {
        return Err(format!("{failed} Mooneye ROM tests failed or timed out").into());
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
        assert!(parse_model("unknown").is_err());
    }

    #[test]
    fn boot_rom_is_rejected_for_gba_legacy_profile() {
        let args = ["roms", "--model", "gba", "--boot-rom", "gba_bios.bin"]
            .into_iter().map(OsString::from);
        assert!(parse_args(args).unwrap_err().contains("GBA BIOS execution is not implemented"));
    }

    #[test]
    fn mooneye_success_signature_checks_the_six_documented_registers() {
        let mut rom = vec![0; 0x8000];
        rom[0x147] = 0;
        rom[0x148] = 0;
        rom[0x149] = 0;
        let mut game = GameBoy::from_rom(rom, ModelSelection::Auto).unwrap();
        assert!(!is_mooneye_success(&game));
        let cpu = game.cpu_mut();
        (cpu.b, cpu.c, cpu.d, cpu.e, cpu.h, cpu.l) = (3, 5, 8, 13, 21, 34);
        assert!(is_mooneye_success(&game));
    }

    #[test]
    fn zero_instruction_budget_is_rejected() {
        let args = ["roms", "0"].into_iter().map(OsString::from);
        assert!(parse_args(args).unwrap_err().contains("greater than zero"));
    }

    #[test]
    fn boot_rom_and_explicit_model_are_parsed_together() {
        let args = ["roms", "250000", "--model=cgb-compat", "--boot-rom", "cgb.bin"]
            .into_iter().map(OsString::from);
        let config = parse_args(args).unwrap();
        assert_eq!(config.instruction_budget, 250_000);
        assert_eq!(config.model, ModelSelection::CgbCompatibility);
        assert_eq!(config.boot_rom_path, Some(PathBuf::from("cgb.bin")));
    }
}
