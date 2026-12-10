use ghostengine::prelude::{Color, DesktopHost, Framebuffer, HostEvent, HostRunControl};
use peaceemu_gb_core::{
    Cartridge as GbCartridge, GameBoy, GbaLegacyHandoffMetadata, JoypadButton, ModelSelection, DOTS_PER_FRAME, GBA_SCREEN_WIDTH,
    GBA_SCREEN_HEIGHT, GBA_LEGACY_VIEWPORT_X, GBA_LEGACY_VIEWPORT_Y,
};
use rustboyadvance_core::prelude::{
    GameBoyAdvance, GamepakBuilder, NullAudio, GBA_BIOS_SIZE,
};
use sdl2::audio::{AudioQueue, AudioSpecDesired};
use std::collections::HashSet;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const WIDTH:usize=160;
const HEIGHT:usize=144;
const FRAME_RATE:f64=59.7275;
const MAX_ROM_BYTES:u64=16*1024*1024;
const DEFAULT_KEYS:[i32;8]=[0x27,0x25,0x26,0x28,0x5A,0x58,0x20,0x0D];

fn key_from_vk(code:i32)->Option<&'static str>{
    Some(match code {
        0x08=>"Backspace",0x09=>"Tab",0x0D=>"Enter",0x10=>"ShiftLeft",0x11=>"ControlLeft",
        0x12=>"AltLeft",0x1B=>"Escape",0x20=>"Space",0x25=>"ArrowLeft",0x26=>"ArrowUp",
        0x27=>"ArrowRight",0x28=>"ArrowDown",0x30=>"Digit0",0x31=>"Digit1",0x32=>"Digit2",
        0x33=>"Digit3",0x34=>"Digit4",0x35=>"Digit5",0x36=>"Digit6",0x37=>"Digit7",
        0x38=>"Digit8",0x39=>"Digit9",0x41=>"KeyA",0x42=>"KeyB",0x43=>"KeyC",0x44=>"KeyD",
        0x45=>"KeyE",0x46=>"KeyF",0x47=>"KeyG",0x48=>"KeyH",0x49=>"KeyI",0x4A=>"KeyJ",
        0x4B=>"KeyK",0x4C=>"KeyL",0x4D=>"KeyM",0x4E=>"KeyN",0x4F=>"KeyO",0x50=>"KeyP",
        0x51=>"KeyQ",0x52=>"KeyR",0x53=>"KeyS",0x54=>"KeyT",0x55=>"KeyU",0x56=>"KeyV",
        0x57=>"KeyW",0x58=>"KeyX",0x59=>"KeyY",0x5A=>"KeyZ",0x70=>"F1",0x71=>"F2",
        0x72=>"F3",0x73=>"F4",0x74=>"F5",0x75=>"F6",0x76=>"F7",0x77=>"F8",
        0x78=>"F9",0x79=>"F10",0x7A=>"F11",0x7B=>"F12",_=>return None,
    })
}

fn parse_keys(value:&str)->Option<[i32;8]>{
    let values=value.split(',').map(str::trim).map(str::parse::<i32>)
        .collect::<Result<Vec<_>,_>>().ok()?;
    match values.len(){
        8=>values.try_into().ok(),
        // PeaceEmu's shared GBA-family profile order is A, B, Select, Start,
        // Right, Left, Up, Down, R, L. Reorder it to the GB host's
        // D-pad, A, B, Select, Start order and ignore the GBA-only buttons.
        10=>Some([
            values[4],values[5],values[6],values[7],
            values[0],values[1],values[2],values[3],
        ]),
        _=>None,
    }
}

fn data_path(rom:&Path,extension:&str,fingerprint:u64)->Result<PathBuf,String>{
    let root=if let Some(local)=std::env::var_os("LOCALAPPDATA"){
        PathBuf::from(local).join("PeaceEmu")
    }else if let Some(data)=std::env::var_os("XDG_DATA_HOME"){
        PathBuf::from(data).join("PeaceEmu")
    }else if let Some(home)=std::env::var_os("HOME"){
        PathBuf::from(home).join(".local/share/PeaceEmu")
    }else{return Err("No writable user data directory is available".into());};
    let name=rom.file_name().and_then(|v|v.to_str()).ok_or("ROM filename is not valid UTF-8")?;
    Ok(root.join("saves/gb").join(format!("{name}-{fingerprint:016x}.{extension}")))
}

fn next_frame_delay(deadline:&mut Instant,period:Duration,now:Instant)->Duration{
    *deadline+=period;
    if *deadline<now{*deadline=now;}
    deadline.saturating_duration_since(now)
}

fn present_frame(target:&mut Framebuffer,pixels:&[u32],gba_compatibility:bool){
    let width=target.width();let height=target.height();
    if width==0||height==0||pixels.len()!=WIDTH*HEIGHT{return;}
    let logical_width=if gba_compatibility{GBA_SCREEN_WIDTH}else{WIDTH};
    let logical_height=if gba_compatibility{GBA_SCREEN_HEIGHT}else{HEIGHT};
    let scale=(width as f64/logical_width as f64).min(height as f64/logical_height as f64);
    let out_w=((logical_width as f64*scale).round() as u32).clamp(1,width);
    let out_h=((logical_height as f64*scale).round() as u32).clamp(1,height);
    let ox=(width-out_w)/2;let oy=(height-out_h)/2;
    let dst=target.pixels_mut();
    dst.fill(Color::BLACK);
    for y in 0..out_h{
        let logical_y=(u64::from(y)*logical_height as u64/u64::from(out_h)) as usize;
        let row=((oy+y)*width+ox) as usize;
        for x in 0..out_w{
            let logical_x=(u64::from(x)*logical_width as u64/u64::from(out_w)) as usize;
            let (red,green,blue)=if gba_compatibility {
                if (GBA_LEGACY_VIEWPORT_X..GBA_LEGACY_VIEWPORT_X+WIDTH).contains(&logical_x)
                    && (GBA_LEGACY_VIEWPORT_Y..GBA_LEGACY_VIEWPORT_Y+HEIGHT).contains(&logical_y) {
                    let source_x=logical_x-GBA_LEGACY_VIEWPORT_X;
                    let source_y=logical_y-GBA_LEGACY_VIEWPORT_Y;
                    let pixel=pixels[source_y*WIDTH+source_x];
                    ((pixel>>16) as u8,(pixel>>8) as u8,pixel as u8)
                } else {
                    (255,255,255)
                }
            } else {
                let source_x=(u64::from(x)*WIDTH as u64/u64::from(out_w)) as usize;
                let source_y=(u64::from(y)*HEIGHT as u64/u64::from(out_h)) as usize;
                let pixel=pixels[source_y*WIDTH+source_x];
                ((pixel>>16) as u8,(pixel>>8) as u8,pixel as u8)
            };
            dst[row+x as usize]=Color::rgb(red,green,blue);
        }
    }
}

fn open_audio(sdl:&sdl2::Sdl)->Option<AudioQueue<i16>>{
    let audio=sdl.audio().ok()?;
    let desired=AudioSpecDesired{freq:Some(44_100),channels:Some(2),samples:Some(1024)};
    let queue=audio.open_queue::<i16,_>(None,&desired).ok()?;
    queue.resume();Some(queue)
}

fn queue_audio(queue:&AudioQueue<i16>,game:&mut GameBoy,muted:bool){
    let mut samples=[[0i16;2];1024];
    let count=game.drain_audio_samples(&mut samples);
    if count==0{return;}
    let mut interleaved=[0i16;2048];
    for (index,[left,right]) in samples.into_iter().take(count).enumerate(){
        interleaved[index*2]=if muted{0}else{left};
        interleaved[index*2+1]=if muted{0}else{right};
    }
    if queue.size()>65_536{queue.clear();}
    if let Err(error)=queue.queue_audio(&interleaved[..count*2]){eprintln!("GB audio queue failed: {error}");}
}

fn send_event(message:&str){println!("{message}");let _=std::io::stdout().flush();}

fn atomic_write(path:&Path,bytes:&[u8])->Result<(),String>{
    let parent=path.parent().unwrap_or_else(||Path::new("."));
    std::fs::create_dir_all(parent).map_err(|e|format!("Could not create save directory: {e}"))?;
    let name=path.file_name().and_then(|v|v.to_str()).ok_or("Save filename is not valid UTF-8")?;
    let temporary=parent.join(format!(".{name}.{}.tmp",std::process::id()));
    let _=std::fs::remove_file(&temporary);
    let result=(||{
        let mut file=std::fs::OpenOptions::new().write(true).create_new(true).open(&temporary)
            .map_err(|e|format!("Could not create temporary save file: {e}"))?;
        file.write_all(bytes).map_err(|e|format!("Could not write temporary save file: {e}"))?;
        file.sync_all().map_err(|e|format!("Could not flush temporary save file: {e}"))?;
        std::fs::rename(&temporary,path).map_err(|e|format!("Could not commit save file: {e}"))?;
        if let Ok(directory)=std::fs::File::open(parent){let _=directory.sync_all();}
        Ok(())
    })();
    if result.is_err(){let _=std::fs::remove_file(&temporary);}
    result
}

fn persist_battery(game:&GameBoy,path:&Path)->Result<(),String>{
    if !game.has_battery(){return Ok(());}
    atomic_write(path,&game.save_persistent_data()).map_err(|e|format!("Could not persist battery data: {e}"))
}

fn build_machine(rom:&[u8],boot:Option<&[u8]>,model:ModelSelection)->Result<GameBoy,String>{
    let game=match boot{
        Some(bytes)=>GameBoy::from_rom_with_boot_rom(rom.to_vec(),model,bytes.to_vec()),
        None=>GameBoy::from_rom(rom.to_vec(),model),
    }.map_err(|error|format!("Could not initialize GB/GBC cartridge: {error}"))?;
    Ok(game)
}

fn build_gba_bootstrap_cartridge() -> Result<rustboyadvance_core::prelude::Cartridge, String> {
    // The GB cartridge is exposed to the SM83 only after the GBA BIOS requests
    // compatibility mode. Until that point the ARM7TDMI BIOS needs a valid,
    // inert Game Pak object to construct the AGB machine.
    let mut rom = vec![0; 0x200];
    rom[0xa0..0xac].copy_from_slice(b"PEACEEMU GB ");
    rom[0xac..0xb0].copy_from_slice(b"PEGB");
    rom[0xb0..0xb2].copy_from_slice(b"01");
    rom[0xb2] = 0x96;
    GamepakBuilder::new()
        .buffer(&rom)
        .without_backup_to_file()
        .build()
        .map_err(|error| format!("Could not create inert GBA bootstrap cartridge: {error}"))
}

/// Execute the real user-supplied AGB BIOS until it requests the CGB-mode
/// handoff. The CGB system-ROM phase and physical bus switch are skipped;
/// the GB core is initialized at its model-specific post-BIOS state.
fn boot_gb_cartridge_through_gba_bios(
    gb_cartridge: GbCartridge,
    bios: &[u8],
    cgb_boot_rom: Option<&[u8]>,
) -> Result<GameBoy, String> {
    if bios.len() != GBA_BIOS_SIZE {
        return Err(format!("Invalid GBA BIOS: expected {GBA_BIOS_SIZE} bytes, got {}", bios.len()));
    }
    let gba_gamepak = build_gba_bootstrap_cartridge()?;
    let mut gba = GameBoyAdvance::try_new(
        bios.to_vec().into_boxed_slice(),
        gba_gamepak,
        NullAudio::new(),
    ).map_err(|error| format!("Could not initialize GBA BIOS: {error}"))?;
    gba.set_game_boy_cartridge_detected(true);

    const MAX_BOOT_FRAMES: usize = 120;
    for frame in 0..MAX_BOOT_FRAMES {
        gba.frame();
        if let Some(request) = gba.legacy_mode_switch_request() {
            eprintln!(
                "GBA BIOS requested legacy mode after {} frame(s) (ARM7 PC={:#010x}, next={:#010x}, STOP KEYINPUT={:#06x})",
                frame + 1,
                request.arm7_pc,
                request.arm7_next_pc,
                request.stop_keyinput,
            );
            // The ARM7 has stopped. Move the physical EWRAM/IWRAM allocations
            // out of the GBA bus and attach them as the CGB WRAM/VRAM backing stores.
            // No RAM snapshot or copy is performed at this boundary.
            let handoff = gba
                .into_legacy_ram(request)
                .map_err(|_| "GBA legacy request became stale before RAM transfer".to_owned())?;
            let (request, ewram, iwram) = handoff.into_parts();
            let metadata = GbaLegacyHandoffMetadata {
                arm7_pc: request.arm7_pc,
                arm7_next_pc: request.arm7_next_pc,
                cartridge_detected: request.cartridge_detected,
                cgb_mode_requested: request.cgb_mode_requested,
                stop_keyinput: request.stop_keyinput,
                gba_master_cycles_at_handoff: request.gba_master_cycles_at_handoff,
            };
            return match cgb_boot_rom {
                Some(boot_rom) => GameBoy::from_cartridge_with_gba_legacy_handoff_and_boot_rom(
                    gb_cartridge,
                    ModelSelection::GbaCompatibility,
                    ewram,
                    iwram,
                    metadata,
                    boot_rom.to_vec(),
                ),
                None => GameBoy::from_cartridge_with_gba_legacy_handoff(
                    gb_cartridge,
                    ModelSelection::GbaCompatibility,
                    ewram,
                    iwram,
                    metadata,
                ),
            }
            .map_err(|error| format!("Could not attach GB cartridge and GBA RAM after handoff: {error}"));
        }
    }
    Err(format!(
        "GBA BIOS did not request GB/CGB compatibility mode within {MAX_BOOT_FRAMES} frames"
    ))
}

fn build_selected_machine(
    rom:&[u8],
    boot:Option<&[u8]>,
    model:ModelSelection,
    gba_bios:Option<&[u8]>,
)->Result<GameBoy,String>{
    match gba_bios {
        Some(bytes) => {
            if model != ModelSelection::GbaCompatibility {
                return Err("--bios is only valid with --model gba".into());
            }
            let cartridge = GbCartridge::from_bytes(rom.to_vec())
                .map_err(|error| format!("Could not parse GB/GBC cartridge before GBA startup: {error}"))?;
            boot_gb_cartridge_through_gba_bios(cartridge, bytes, boot)
        }
        None => build_machine(rom, boot, model),
    }
}

fn parse_model_selection(value:Option<&str>,default_model:ModelSelection)->Result<ModelSelection,String>{
    match value {
        None=>Ok(default_model),
        Some("auto")=>Ok(ModelSelection::Auto),
        Some("dmg")=>Ok(ModelSelection::Dmg),
        Some("cgb")=>Ok(ModelSelection::Cgb),
        Some("cgb-compat")=>Ok(ModelSelection::CgbCompatibility),
        Some("gba")=>Ok(ModelSelection::GbaCompatibility),
        Some(value)=>Err(format!("Unknown model '{value}'; use auto, dmg, cgb, cgb-compat or gba")),
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct GbHostOptions<'a> {
    model: Option<&'a str>,
    boot_rom: Option<&'a str>,
    gba_bios: Option<&'a str>,
    keys: Option<&'a str>,
}

/// Parse every option exactly once. Rejecting unknown, duplicate, or incomplete
/// flags avoids silently starting with the wrong hardware/firmware combination.
fn parse_options(args: &[String]) -> Result<GbHostOptions<'_>, String> {
    let mut options = GbHostOptions::default();
    let mut index = 0;
    while index < args.len() {
        let flag = args[index].as_str();
        let value = args.get(index + 1).ok_or_else(|| format!("{flag} requires a value"))?;
        if value.starts_with("--") {
            return Err(format!("{flag} requires a value"));
        }
        let slot = match flag {
            "--model" => &mut options.model,
            "--boot-rom" => &mut options.boot_rom,
            "--bios" => &mut options.gba_bios,
            "--keys" => &mut options.keys,
            _ => return Err(format!("Unknown option '{flag}'")),
        };
        if slot.replace(value.as_str()).is_some() {
            return Err(format!("Option '{flag}' may only be specified once"));
        }
        index += 2;
    }
    Ok(options)
}

fn run(default_model:ModelSelection)->Result<(),String>{
    let mut args=std::env::args().skip(1);
    let first=args.next().ok_or("Usage: peaceemu-gb-desktop <game.gb|game.gbc> [--model auto|dmg|cgb|cgb-compat|gba] [--boot-rom <path>] [--bios <gba-bios.bin>] [--keys <8 or 10 virtual-key-codes>]")?;
    if first=="--help"||first=="-h"{
        println!("PeaceEmu GB/GBC {}\n\nUsage: peaceemu-gb-desktop <game.gb|game.gbc> [OPTIONS]\n\nOptions:\n  --model auto|dmg|cgb|cgb-compat|gba\n  --boot-rom <256-byte DMG or 2304-byte CGB boot image>\n  --bios <user-supplied 16 KiB GBA BIOS; requires --model gba>\n  --keys <8 or 10 virtual-key-codes>\n  -h, --help\n  -V, --version",env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if first=="--version"||first=="-V"{println!("PeaceEmu GB/GBC {}",env!("CARGO_PKG_VERSION"));return Ok(());}
    let rom_path=PathBuf::from(first);
    let metadata=std::fs::metadata(&rom_path).map_err(|error|format!("Could not inspect ROM: {error}"))?;
    if !metadata.is_file()||metadata.len()>MAX_ROM_BYTES{return Err("ROM must be a regular file no larger than 16 MiB".into());}
    let rom=std::fs::read(&rom_path).map_err(|error|format!("Could not read ROM: {error}"))?;
    let rest=args.collect::<Vec<_>>();
    let options=parse_options(&rest)?;
    let model=parse_model_selection(options.model,default_model)?;
    let boot=options.boot_rom
        .map(|path|std::fs::read(path).map_err(|error|format!("Could not read boot ROM: {error}")))
        .transpose()?;
    let bios=if let Some(path)=options.gba_bios{
        if model!=ModelSelection::GbaCompatibility {
            return Err("--bios is only valid with --model gba".into());
        }
        let metadata=std::fs::metadata(path).map_err(|error|format!("Could not inspect GBA BIOS: {error}"))?;
        if !metadata.is_file() || metadata.len()!=GBA_BIOS_SIZE as u64 {
            return Err(format!("Invalid GBA BIOS: expected a regular {GBA_BIOS_SIZE}-byte file"));
        }
        let bytes=std::fs::read(path).map_err(|error|format!("Could not read GBA BIOS: {error}"))?;
        if bytes.len()!=GBA_BIOS_SIZE {
            return Err(format!("Invalid GBA BIOS: expected {GBA_BIOS_SIZE} bytes, got {}",bytes.len()));
        }
        Some(bytes)
    }else{None};
    let key_codes=match options.keys{
        Some(value)=>parse_keys(value)
            .ok_or("--keys requires eight or ten comma-separated integer codes")?,
        None=>DEFAULT_KEYS,
    };
    let mut mapped_keys=key_codes.map(key_from_vk);
    let mut game=build_selected_machine(&rom,boot.as_deref(),model,bios.as_deref())?;
    let battery_path=data_path(&rom_path,"sav",game.rom_fingerprint())?;
    if game.has_battery()&&battery_path.is_file(){
        let saved=std::fs::read(&battery_path).map_err(|error|format!("Could not read battery save: {error}"))?;
        game.load_persistent_data(&saved).map_err(|error|format!("Battery save does not match this ROM: {error}"))?;
    }

    let sdl=sdl2::init().map_err(|error|format!("SDL initialization failed: {error}"))?;
    let audio=open_audio(&sdl);
    let (sender,receiver)=mpsc::channel::<String>();
    thread::spawn(move||{
        for line in std::io::stdin().lock().lines(){
            match line{
                Ok(command) if command.len()<=256=>if sender.send(command).is_err(){return;},
                Ok(_)=>eprintln!("Ignoring oversized host command"),
                Err(error)=>{eprintln!("Host command pipe closed: {error}");break;}
            }
        }
        let _=sender.send("QUIT".into());
    });

    let mut pressed=HashSet::<String>::new();
    let buttons=[JoypadButton::Right,JoypadButton::Left,JoypadButton::Up,JoypadButton::Down,
        JoypadButton::A,JoypadButton::B,JoypadButton::Select,JoypadButton::Start];
    let mut running=true;let mut paused=false;let mut turbo=false;let mut turbo_speed=4.0f32;
    let mut mute=false;let mut fullscreen=false;
    let mut frame_period=Duration::from_secs_f64(1.0/FRAME_RATE);
    let mut deadline=Instant::now();
    let mut last_battery_save=Instant::now();
    let mut rumble_state=game.rumble_enabled();
    let gba_compatibility=game.is_gba_compatibility();
    let (display_width,display_height)=game.display_dimensions();
    let title=format!("PeaceEmu · {}{}",rom_path.file_name().and_then(|v|v.to_str()).unwrap_or("Game Boy"),
        if gba_compatibility{" · GBA legacy mode"}else{""});
    send_event("EVENT|STATE|RUNNING");
    DesktopHost::run_with_host_events_control(&title,display_width as u32*4,display_height as u32*4,
        move|framebuffer,events,_clipboard|{
            for event in events{
                match event{
                    HostEvent::CloseRequested=>running=false,
                    HostEvent::FocusChanged{focused:false}=>pressed.clear(),
                    HostEvent::Input(input)=>for key in input.key_events{
                        if key.pressed{pressed.insert(key.physical_key);}else{pressed.remove(&key.physical_key);}
                    },
                    _=>{}
                }
            }
            while let Ok(command)=receiver.try_recv(){
                let mut parts=command.split_whitespace();
                match parts.next().unwrap_or(""){
                    "PAUSE"=>{paused=true;send_event("EVENT|STATE|PAUSED");},
                    "RESUME"=>{paused=false;deadline=Instant::now();send_event("EVENT|STATE|RUNNING");},
                    "QUIT"=>{running=false;send_event("EVENT|STATE|CLOSED");},
                    "FULLSCREEN"=>fullscreen=true,
                    "TOGGLE_TURBO"=>{
                        turbo=!turbo;let speed=if turbo{turbo_speed}else{1.0};
                        frame_period=Duration::from_secs_f64(1.0/(FRAME_RATE*f64::from(speed)));deadline=Instant::now();
                    },
                    "TURBO_SPEED"=>if let Some(value)=parts.next().and_then(|v|v.parse::<f32>().ok()){
                        turbo_speed=value.clamp(0.5,8.0);let speed=if turbo{turbo_speed}else{1.0};
                        frame_period=Duration::from_secs_f64(1.0/(FRAME_RATE*f64::from(speed)));deadline=Instant::now();
                    },
                    "TURBO_MUTE_AUDIO"=>mute=parts.next().is_some_and(|v|v=="1"),
                    "KEYS"=>if let Some(value)=parts.next(){if let Some(keys)=parse_keys(value){mapped_keys=keys.map(key_from_vk);}},
                    "SAVE_STATE"=>match game.save_state().and_then(|bytes|{
                        let path=data_path(&rom_path,"state",game.rom_fingerprint()).map_err(peaceemu_gb_core::SaveStateError::Codec)?;
                        atomic_write(&path,&bytes).map_err(peaceemu_gb_core::SaveStateError::Codec)
                    }){
                        Ok(())=>send_event("EVENT|SAVE_STATE|OK"),Err(error)=>send_event(&format!("ERROR Save state: {error}")),
                    },
                    "LOAD_STATE"=>match data_path(&rom_path,"state",game.rom_fingerprint()).and_then(|path|std::fs::read(path).map_err(|e|format!("Could not read state: {e}"))).and_then(|bytes|game.load_state(&bytes).map_err(|e|format!("Could not restore state: {e}"))){
                        Ok(())=>send_event("EVENT|LOAD_STATE|OK"),Err(error)=>send_event(&format!("ERROR {error}")),
                    },
                    "RESET"=>{let _=persist_battery(&game,&battery_path);match build_selected_machine(&rom,boot.as_deref(),model,bios.as_deref()){
                        Ok(mut reset)=>{
                            if reset.has_battery()&&battery_path.is_file(){
                                if let Ok(saved)=std::fs::read(&battery_path){let _=reset.load_persistent_data(&saved);}
                            }
                            game=reset;deadline=Instant::now();
                            let next_rumble=game.rumble_enabled();
                            if next_rumble!=rumble_state{rumble_state=next_rumble;send_event(if rumble_state{"EVENT|RUMBLE|ON"}else{"EVENT|RUMBLE|OFF"});}
                            send_event("EVENT|RESET|OK");
                        },
                        Err(error)=>send_event(&format!("ERROR Reset failed: {error}")),
                    }},
                    _=>eprintln!("Ignoring unknown host command: {command}"),
                }
            }
            if !running{
                if rumble_state{send_event("EVENT|RUMBLE|OFF");rumble_state=false;}
                if let Err(error)=persist_battery(&game,&battery_path){send_event(&format!("ERROR {error}"));}
                return HostRunControl::Exit;
            }
            if !paused{
                for (index,button) in buttons.iter().enumerate(){
                    let down=mapped_keys[index].is_some_and(|key|pressed.contains(key));
                    game.set_button(*button,down);
                }
                match game.run_for_master_dots(DOTS_PER_FRAME){
                    Ok(_frame_ready)=>{
                        let next_rumble=game.rumble_enabled();
                        if next_rumble!=rumble_state{rumble_state=next_rumble;send_event(if rumble_state{"EVENT|RUMBLE|ON"}else{"EVENT|RUMBLE|OFF"});}
                    },
                    Err(error)=>{send_event(&format!("ERROR CPU fault: {error}"));let _=persist_battery(&game,&battery_path);running=false;return HostRunControl::Exit;}
                }
                if let Some(queue)=audio.as_ref(){queue_audio(queue,&mut game,mute);}
                if last_battery_save.elapsed()>=Duration::from_secs(5){
                    if let Err(error)=persist_battery(&game,&battery_path){send_event(&format!("ERROR {error}"));}
                    last_battery_save=Instant::now();
                }
            }
            present_frame(framebuffer,game.framebuffer(),gba_compatibility);
            if fullscreen{fullscreen=false;HostRunControl::ToggleFullscreen}
            else if paused{HostRunControl::RedrawAfter(Duration::from_millis(25))}
            else{let now=Instant::now();HostRunControl::RedrawAfter(next_frame_delay(&mut deadline,frame_period,now))}
        }
    ).map_err(|error|format!("GhostEngine desktop host failed: {error}"))?;

    send_event("EVENT|STATE|CLOSED");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal ARM BIOS program that refuses to switch to legacy mode unless
    /// the physical GB-cartridge detect input is visible at WAITCNT bit 15.
    /// This exercises the signal through the ARM7TDMI bus, not just a direct
    /// register read in a unit test.
    fn synthetic_bios_that_checks_gb_cartridge_detect() -> Vec<u8> {
        let mut bios = vec![0; GBA_BIOS_SIZE];
        let instructions = [
            0xE59F_0024u32, // LDR r0, [pc, #36] -> WAITCNT (0x04000204)
            0xE1D0_10B0,    // LDRH r1, [r0]
            0xE311_0C80,    // TST r1, #0x8000
            0x0AFF_FFFB,    // BEQ back to WAITCNT read while cartridge detect is low
            0xE59F_0018,    // LDR r0, [pc, #24] -> DISPCNT (0x04000000)
            0xE3A0_1008,    // MOV r1, #8
            0xE1C0_10B0,    // STRH r1, [r0]
            0xE59F_0014,    // LDR r0, [pc, #20] -> HALTCNT (0x04000301)
            0xE3A0_1080,    // MOV r1, #0x80
            0xE5C0_1000,    // STRB r1, [r0]
            0xEAFF_FFFE,    // B . (must remain unused after HALTCNT)
            0x0400_0204,    // WAITCNT
            0x0400_0000,    // DISPCNT
            0x0000_0000,    // alignment / unused literal
            0x0400_0301,    // HALTCNT
        ];
        for (index, instruction) in instructions.into_iter().enumerate() {
            let offset = index * 4;
            bios[offset..offset + 4].copy_from_slice(&instruction.to_le_bytes());
        }
        bios
    }
    #[test]
    fn gba_bootstrap_cartridge_is_valid_for_the_arm7tdmi_machine() {
        let _cartridge=build_gba_bootstrap_cartridge().expect("bootstrap Game Pak header should parse");
    }

    /// BIOS fixture that writes sentinel bytes into physical EWRAM and IWRAM
    /// before requesting the CGB switch. Literal addresses live outside the code.
    fn synthetic_bios_that_seeds_legacy_ram() -> Vec<u8> {
        let mut bios = vec![0; GBA_BIOS_SIZE];
        let instructions = [
            0xE59F_0078u32, // LDR r0, [pc, #0x78] -> EWRAM 0x02010000
            0xE3A0_1042,    // MOV r1, #0x42
            0xE5C0_1000,    // STRB r1, [r0]
            0xE59F_0070,    // LDR r0, [pc, #0x70] -> IWRAM 0x03000000
            0xE3A0_10A5,    // MOV r1, #0xA5
            0xE5C0_1000,    // STRB r1, [r0]
            0xE59F_0068,    // LDR r0, [pc, #0x68] -> DISPCNT 0x04000000
            0xE3A0_1008,    // MOV r1, #8
            0xE1C0_10B0,    // STRH r1, [r0]
            0xE59F_0060,    // LDR r0, [pc, #0x60] -> HALTCNT 0x04000301
            0xE3A0_1080,    // MOV r1, #0x80
            0xE5C0_1000,    // STRB r1, [r0]
            0xEAFF_FFFE,    // B . (must remain unused after HALTCNT)
        ];
        for (index, instruction) in instructions.into_iter().enumerate() {
            let offset = index * 4;
            bios[offset..offset + 4].copy_from_slice(&instruction.to_le_bytes());
        }
        for (offset, address) in [
            (0x80, 0x0201_0000u32),
            (0x84, 0x0300_0000u32),
            (0x88, 0x0400_0000u32),
            (0x8C, 0x0400_0301u32),
        ] {
            bios[offset..offset + 4].copy_from_slice(&address.to_le_bytes());
        }
        bios
    }

    #[test]
    fn synthetic_gba_bios_executes_until_the_legacy_switch_and_starts_sm83() {
        let bios = synthetic_bios_that_checks_gb_cartridge_detect();

        let mut rom=vec![0;0x8000];
        rom[0x100..0x104].copy_from_slice(&[0x00,0xC3,0x00,0x01]);
        let cartridge=GbCartridge::from_bytes(rom).expect("test GB cartridge should parse");
        let game=boot_gb_cartridge_through_gba_bios(cartridge,&bios,None)
            .expect("synthetic GBA BIOS should request the legacy-mode handoff");
        assert!(game.is_gba_compatibility());
    }

    #[test]
    fn gba_handoff_moves_physical_ewram_and_iwram_into_the_cgb_memory_map() {
        let mut rom = vec![0; 0x8000];
        rom[0x143] = 0x80; // CGB-capable cartridge
        rom[0x100..0x104].copy_from_slice(&[0x00, 0xC3, 0x00, 0x01]);
        let cartridge = GbCartridge::from_bytes(rom).expect("CGB cartridge should parse");
        let bios = synthetic_bios_that_seeds_legacy_ram();

        let game = boot_gb_cartridge_through_gba_bios(cartridge, &bios, None)
            .expect("AGB BIOS should transfer its physical RAM into the CGB bus");

        assert_eq!(game.bus().read(0xC000), 0x42, "EWRAM low byte must become CGB WRAM");
        assert_eq!(game.bus().read(0x8000), 0xA5, "IWRAM lane A must become bank 0 VRAM");
        let handoff = game.gba_legacy_handoff().expect("BIOS request provenance must reach the GB machine");
        assert!(handoff.cartridge_detected);
        assert!(handoff.cgb_mode_requested);
        assert!(handoff.arm7_pc >= 8);
        assert!(handoff.arm7_next_pc < 0x4000);
        assert!(handoff.gba_master_cycles_at_handoff > 0, "handoff must retain the stopped AGB scheduler epoch");
    }

    #[test]
    fn cgb_boot_rom_reads_the_transferred_physical_ram_before_unmapping() {
        let mut rom = vec![0; 0x8000];
        rom[0x143] = 0x80;
        rom[0x100..0x104].copy_from_slice(&[0x00, 0xC3, 0x00, 0x01]);
        let cartridge = GbCartridge::from_bytes(rom).unwrap();
        let agb_bios = synthetic_bios_that_seeds_legacy_ram();

        // CGB boot firmware reads the WRAM and VRAM aliases while the boot
        // overlay is still mapped. No host-side copy seeds these registers.
        let mut cgb_boot = vec![0; 0x900];
        cgb_boot[0..3].copy_from_slice(&[0xFA, 0x00, 0xC0]); // LD A, ($C000)
        cgb_boot[3] = 0x47; // LD B, A
        cgb_boot[4..7].copy_from_slice(&[0xFA, 0x00, 0x80]); // LD A, ($8000)
        cgb_boot[7] = 0x4F; // LD C, A

        let mut game = boot_gb_cartridge_through_gba_bios(
            cartridge, &agb_bios, Some(&cgb_boot),
        ).expect("AGB BIOS should transfer RAM and start the CGB boot ROM");

        let handoff = game.gba_legacy_handoff().expect("handoff provenance must survive CGB boot startup");
        assert!(handoff.cartridge_detected);
        assert!(handoff.cgb_mode_requested);
        assert_eq!(game.cpu().pc, 0);
        assert_eq!(game.bus().read(0), 0xFA, "CGB boot overlay must be mapped");
        assert_eq!(game.bus().read(0xFF40), 0, "LCD must begin in boot-time reset state");
        assert_eq!(game.bus().read(0xFF44), 0, "LY must begin at line zero");
        assert!(!game.ppu().lcd_enabled(), "PPU must not inherit the GBA LCD state");

        game.step().unwrap();
        game.step().unwrap();
        assert_eq!(game.cpu().b, 0x42, "CGB firmware must read transferred EWRAM as WRAM");
        game.step().unwrap();
        game.step().unwrap();
        assert_eq!(game.cpu().c, 0xA5, "CGB firmware must read transferred IWRAM as VRAM");

        let state = game.save_state().unwrap();
        game.step().unwrap();
        game.load_state(&state).unwrap();
        assert_eq!(game.cpu().b, 0x42);
        assert_eq!(game.cpu().c, 0xA5);
        assert_eq!(game.bus().read(0), 0xFA, "boot overlay must survive save/load");
        assert_eq!(game.gba_legacy_handoff(), Some(handoff), "request provenance and AGB cycle epoch must survive save/load");
    }

    #[test]
    fn gba_handoff_moves_the_existing_mapper_state_into_the_sm83_bus() {
        let mut rom=vec![0;4*0x4000];
        for (bank,bytes) in rom.chunks_exact_mut(0x4000).enumerate(){bytes.fill(bank as u8);}
        rom[0x100..0x104].copy_from_slice(&[0x00,0xC3,0x00,0x01]);
        rom[0x147]=0x01; // MBC1
        rom[0x148]=0x01; // four ROM banks
        rom[0x149]=0x00;
        let mut cartridge=GbCartridge::from_bytes(rom).expect("MBC1 cartridge should parse");
        cartridge.write(0x2000,2);

        let bios = synthetic_bios_that_checks_gb_cartridge_detect();
        let game=boot_gb_cartridge_through_gba_bios(cartridge,&bios,None)
            .expect("GBA BIOS should hand off to the SM83");
        assert_eq!(game.bus().read(0x4000),2,"MBC1 bank selection must survive the ownership transfer");
    }

    /// BIOS sequence that requests CGB legacy mode without checking WAITCNT.
    /// The GBA core must still reject the handoff when no GB cartridge is present.
    fn synthetic_bios_that_requests_legacy_mode_without_detect_check() -> Vec<u8> {
        let mut bios = synthetic_bios_that_checks_gb_cartridge_detect();
        for index in 0..4 {
            let offset = index * 4;
            bios[offset..offset + 4].copy_from_slice(&0xE1A0_0000u32.to_le_bytes()); // NOP
        }
        bios
    }

    #[test]
    fn gba_bios_cannot_request_legacy_handoff_without_cartridge_detect() {
        let bios = synthetic_bios_that_checks_gb_cartridge_detect();
        let gba_gamepak = build_gba_bootstrap_cartridge().unwrap();
        let mut gba = GameBoyAdvance::try_new(
            bios.into_boxed_slice(),
            gba_gamepak,
            NullAudio::new(),
        )
        .expect("synthetic BIOS should initialize");
        // Deliberately leave the physical cartridge-detect line low.
        gba.frame();
        assert!(!gba.is_legacy_mode_switch_pending());
    }

    #[test]
    fn gba_bios_handoff_waits_for_cartridge_detect_to_become_present() {
        let bios = synthetic_bios_that_checks_gb_cartridge_detect();
        let gba_gamepak = build_gba_bootstrap_cartridge().unwrap();
        let mut gba = GameBoyAdvance::try_new(
            bios.into_boxed_slice(),
            gba_gamepak,
            NullAudio::new(),
        )
        .expect("synthetic BIOS should initialize");

        // The BIOS loops while WAITCNT bit 15 is low.
        gba.frame();
        assert!(!gba.is_legacy_mode_switch_pending());

        // Raising the physical detect input must let the running BIOS proceed.
        gba.set_game_boy_cartridge_detected(true);
        gba.frame();
        assert!(gba.is_legacy_mode_switch_pending());
    }

    #[test]
    fn gba_core_rejects_unchecked_legacy_handoff_without_cartridge_detect() {
        let bios = synthetic_bios_that_requests_legacy_mode_without_detect_check();
        let gba_gamepak = build_gba_bootstrap_cartridge().unwrap();
        let mut gba = GameBoyAdvance::try_new(
            bios.into_boxed_slice(),
            gba_gamepak,
            NullAudio::new(),
        )
        .expect("synthetic BIOS should initialize");

        gba.frame();
        assert!(!gba.game_boy_cartridge_detected());
        assert!(!gba.is_legacy_mode_switch_pending());

        // The same request becomes valid once the physical detect input is high.
        gba.set_game_boy_cartridge_detected(true);
        assert!(gba.is_legacy_mode_switch_pending());
    }

    #[test]
    fn gba_bios_handoff_selects_the_cgb_legacy_register_profile() {
        let mut rom = test_rom();
        rom[0x143] = 0xC0; // CGB-only cartridge.
        let cartridge = GbCartridge::from_bytes(rom).expect("CGB-only cartridge should parse");
        let game = boot_gb_cartridge_through_gba_bios(
            cartridge,
            &synthetic_bios_that_checks_gb_cartridge_detect(),
            None,
        )
        .expect("GBA BIOS should hand off to CGB legacy mode");

        assert!(game.is_gba_compatibility());
        assert!(game.mode().color_features_enabled());
        assert_eq!(game.cpu().af(), 0x1100);
        assert_eq!(game.cpu().bc(), 0x0100);
        assert_eq!(game.cpu().de(), 0x0056);
        assert_eq!(game.cpu().hl(), 0x000D);
        assert_eq!(game.cpu().sp, 0xFFFE);
        assert_eq!(game.cpu().pc, 0x0100);
        assert_eq!(game.bus().read(0xFF4F), 0xFE);
    }

    #[test]
    fn selected_machine_uses_the_gba_bios_only_when_supplied() {
        let mut rom=vec![0;0x8000];
        rom[0x100..0x104].copy_from_slice(&[0x00,0xC3,0x00,0x01]);
        rom[0x147]=0;
        rom[0x148]=0;
        rom[0x149]=0;
        // Header checksum and logo are not validated by the GB core's mapper parser.
        let game=build_selected_machine(&rom,None,ModelSelection::GbaCompatibility,None)
            .expect("skip-BIOS legacy mode remains available");
        assert!(game.is_gba_compatibility());
        let cartridge=GbCartridge::from_bytes(rom.clone()).unwrap();
        assert!(boot_gb_cartridge_through_gba_bios(cartridge,&[0;GBA_BIOS_SIZE-1],None).is_err());
    }

    #[test]
    fn selected_machine_rejects_gba_bios_for_non_gba_models() {
        let rom=test_rom();
        assert!(build_selected_machine(&rom,None,ModelSelection::Cgb,Some(&vec![0;GBA_BIOS_SIZE]))
            .unwrap_err().contains("only valid with --model gba"));
    }

    #[test]
    fn selected_machine_runs_cgb_boot_rom_after_agb_bios_handoff() {
        let rom=test_rom();
        let agb_bios=synthetic_bios_that_checks_gb_cartridge_detect();
        let mut cgb_boot=vec![0;0x900];
        cgb_boot[0]=0x3E; // LD A, d8
        cgb_boot[1]=0x6D;

        let mut game=build_selected_machine(
            &rom,
            Some(&cgb_boot),
            ModelSelection::GbaCompatibility,
            Some(&agb_bios),
        ).expect("AGB BIOS handoff should start the supplied CGB boot ROM");

        assert!(game.is_gba_compatibility());
        assert_eq!(game.cpu().pc,0);
        assert_eq!(game.bus().read(0),0x3E);
        game.step().unwrap();
        assert_eq!(game.cpu().a,0x6D);
    }

    fn test_rom()->Vec<u8>{
        let mut rom=vec![0;0x8000];
        rom[0x100..0x104].copy_from_slice(&[0x00,0xC3,0x00,0x01]);
        rom[0x147]=0;rom[0x148]=0;rom[0x149]=0;
        rom
    }

    #[test]
    fn gba_host_options_are_order_independent() {
        let args = vec![
            "--bios".into(), "gba.bin".into(),
            "--keys".into(), "1,2,3,4,5,6,7,8".into(),
            "--model".into(), "gba".into(),
        ];
        assert_eq!(
            parse_options(&args).unwrap(),
            GbHostOptions {
                model: Some("gba"),
                boot_rom: None,
                gba_bios: Some("gba.bin"),
                keys: Some("1,2,3,4,5,6,7,8"),
            }
        );
    }

    #[test]
    fn gba_host_options_reject_unknown_duplicate_and_missing_values() {
        assert!(parse_options(&vec!["--unknown".into(), "value".into()]).is_err());
        assert!(parse_options(&vec!["--bios".into(), "a.bin".into(), "--bios".into(), "b.bin".into()]).is_err());
        assert!(parse_options(&vec!["--bios".into()]).is_err());
        assert!(parse_options(&vec!["--bios".into(), "--model".into()]).is_err());
    }

    #[test]
    fn eight_key_profile_uses_game_boy_host_order_unchanged() {
        assert_eq!(parse_keys("1,2,3,4,5,6,7,8"), Some([1,2,3,4,5,6,7,8]));
    }

    #[test]
    fn shared_ten_key_profile_is_reordered_to_game_boy_button_order() {
        assert_eq!(
            parse_keys("10,11,12,13,14,15,16,17,18,19"),
            Some([14,15,16,17,10,11,12,13]),
        );
    }

    #[test]
    fn invalid_key_profile_lengths_are_rejected() {
        assert_eq!(parse_keys("1,2,3,4,5,6,7"), None);
        assert_eq!(parse_keys("1,2,3,4,5,6,7,8,9"), None);
        assert_eq!(parse_keys("1,2,3,4,5,6,7,8,9,10,11"), None);
    }

    #[test]
    fn combined_module_defaults_gb_roms_to_gba_compatibility_but_allows_override() {
        assert_eq!(
            parse_model_selection(None, ModelSelection::GbaCompatibility).unwrap(),
            ModelSelection::GbaCompatibility
        );
        assert_eq!(
            parse_model_selection(None, ModelSelection::Auto).unwrap(),
            ModelSelection::Auto
        );
        assert_eq!(
            parse_model_selection(Some("cgb"), ModelSelection::GbaCompatibility).unwrap(),
            ModelSelection::Cgb
        );
        assert_eq!(
            parse_model_selection(Some("gba"), ModelSelection::Auto).unwrap(),
            ModelSelection::GbaCompatibility
        );
        assert_eq!(parse_model_selection(Some("cgb-compat"), ModelSelection::Auto).unwrap(),ModelSelection::CgbCompatibility);
        assert!(parse_model_selection(Some("invalid"), ModelSelection::Auto).is_err());
    }

    #[test]
    fn shared_gba_key_profile_is_accepted_for_gb_and_ignores_r_l() {
        assert_eq!(parse_keys("1,2,3,4,5,6,7,8,9,10"),Some([5,6,7,8,1,2,3,4]));
        assert_eq!(parse_keys("1,2,3,4,5,6,7,8"),Some([1,2,3,4,5,6,7,8]));
        assert!(parse_keys("1,2,3,4,5,6,7,8,9").is_none());
    }

    #[test]
    fn atomic_write_replaces_existing_saves_without_a_delete_window() {
        let root=std::env::temp_dir().join(format!("peaceemu-gb-atomic-{}",std::process::id()));
        let _=std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let path=root.join("battery.sav");
        atomic_write(&path,b"old").unwrap();
        atomic_write(&path,b"new-save").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(),b"new-save");
        let entries=std::fs::read_dir(&root).unwrap().count();
        assert_eq!(entries,1,"temporary save file was left behind");
        std::fs::remove_dir_all(root).unwrap();
    }
}

pub(crate) fn run_entry(){
    run_entry_with_default_model(ModelSelection::Auto);
}

/// Entry point used by the installed combined GBA module when the input is a GB/GBC ROM.
pub(crate) fn run_gba_compatibility_entry(){
    run_entry_with_default_model(ModelSelection::GbaCompatibility);
}

fn run_entry_with_default_model(default_model:ModelSelection){
    if let Err(error)=run(default_model){eprintln!("PeaceEmu GB/GBC module: {error}");send_event(&format!("ERROR {error}"));std::process::exit(1);}
}


