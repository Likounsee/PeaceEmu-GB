use peaceemu_gb_core::{GameBoy,ModelSelection};
use std::path::{Path,PathBuf};

const DEFAULT_INSTRUCTION_BUDGET:u64=10_000_000;

fn collect_roms(root:&Path,output:&mut Vec<PathBuf>)->std::io::Result<()> {
    for entry in std::fs::read_dir(root)? {
        let entry=entry?;let path=entry.path();
        if path.is_dir(){collect_roms(&path,output)?;}
        else if path.extension().is_some_and(|ext|{let ext=ext.to_string_lossy();ext.eq_ignore_ascii_case("gb")||ext.eq_ignore_ascii_case("gbc")}){
            output.push(path);
        }
    }
    Ok(())
}

fn is_mooneye_success(game:&GameBoy)->bool {
    let cpu=game.cpu();
    (cpu.b,cpu.c,cpu.d,cpu.e,cpu.h,cpu.l)==(3,5,8,13,21,34)
}

fn run_rom(path:&Path,budget:u64)->Result<bool,String> {
    let rom=std::fs::read(path).map_err(|e|format!("read failed: {e}"))?;
    let mut game=GameBoy::from_rom(rom,ModelSelection::Auto).map_err(|e|format!("cartridge rejected: {e}"))?;
    for _ in 0..budget {
        if is_mooneye_success(&game){return Ok(true);}
        game.step().map_err(|e|format!("CPU fault: {e}"))?;
    }
    Ok(is_mooneye_success(&game))
}

fn main()->Result<(),Box<dyn std::error::Error>> {
    let mut args=std::env::args().skip(1);
    let root=PathBuf::from(args.next().ok_or("usage: cargo run --release --example mooneye_suite -- <mooneye-rom-directory> [instruction-budget]")?);
    let budget=args.next().map(|v|v.parse::<u64>()).transpose()?.unwrap_or(DEFAULT_INSTRUCTION_BUDGET);
    if budget==0{return Err("instruction budget must be greater than zero".into());}
    let mut roms=Vec::new();collect_roms(&root,&mut roms)?;roms.sort();
    if roms.is_empty(){return Err(format!("no .gb/.gbc test ROMs found under {}",root.display()).into());}
    let mut passed=0usize;let mut failed=0usize;
    for path in &roms {
        match run_rom(path,budget) {
            Ok(true)=>{passed+=1;println!("PASS {}",path.display());}
            Ok(false)=>{failed+=1;println!("TIMEOUT {}",path.display());}
            Err(error)=>{failed+=1;println!("FAIL {}: {error}",path.display());}
        }
    }
    println!("Mooneye result: {passed}/{} passed, {failed} failed (budget: {budget} instructions/ROM)",roms.len());
    if failed!=0{return Err(format!("{failed} Mooneye ROM tests failed or timed out").into());}
    Ok(())
}
