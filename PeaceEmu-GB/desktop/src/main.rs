use rustboyadvance_core::prelude::{
    DynAudioInterface, GameBoyAdvance, GamepakBuilder, NullAudio, SimpleAudioInterface,
    DISPLAY_HEIGHT, DISPLAY_WIDTH,
};
use rustboyadvance_core::keypad::KEYINPUT_ALL_RELEASED;
use rustboyadvance_utils::Consumer;
use sdl2::audio::{AudioQueue, AudioSpecDesired};
use sdl2::event::Event;
use sdl2::keyboard::Keycode;
use sdl2::pixels::PixelFormatEnum;
use sdl2::render::{Canvas, Texture};
use sdl2::video::{FullscreenType, Window};
use std::collections::HashSet;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const DEFAULT_KEYS: [i32; 10] = [
    0x5a, // A
    0x58, // B
    0x20, // Select
    0x0d, // Start
    0x27, // Right
    0x25, // Left
    0x26, // Up
    0x28, // Down
    0x53, // R
    0x41, // L
];

fn key_from_vk(code: i32) -> Option<Keycode> {
    Some(match code {
        0x08 => Keycode::Backspace,
        0x09 => Keycode::Tab,
        0x0d => Keycode::Return,
        0x10 => Keycode::LShift,
        0x11 => Keycode::LCtrl,
        0x12 => Keycode::LAlt,
        0x1b => Keycode::Escape,
        0x20 => Keycode::Space,
        0x21 => Keycode::PageUp,
        0x22 => Keycode::PageDown,
        0x23 => Keycode::End,
        0x24 => Keycode::Home,
        0x25 => Keycode::Left,
        0x26 => Keycode::Up,
        0x27 => Keycode::Right,
        0x28 => Keycode::Down,
        0x2d => Keycode::Insert,
        0x2e => Keycode::Delete,
        0x30 => Keycode::Num0, 0x31 => Keycode::Num1, 0x32 => Keycode::Num2,
        0x33 => Keycode::Num3, 0x34 => Keycode::Num4, 0x35 => Keycode::Num5,
        0x36 => Keycode::Num6, 0x37 => Keycode::Num7, 0x38 => Keycode::Num8,
        0x39 => Keycode::Num9,
        0x41 => Keycode::A, 0x42 => Keycode::B, 0x43 => Keycode::C, 0x44 => Keycode::D,
        0x45 => Keycode::E, 0x46 => Keycode::F, 0x47 => Keycode::G, 0x48 => Keycode::H,
        0x49 => Keycode::I, 0x4a => Keycode::J, 0x4b => Keycode::K, 0x4c => Keycode::L,
        0x4d => Keycode::M, 0x4e => Keycode::N, 0x4f => Keycode::O, 0x50 => Keycode::P,
        0x51 => Keycode::Q, 0x52 => Keycode::R, 0x53 => Keycode::S, 0x54 => Keycode::T,
        0x55 => Keycode::U, 0x56 => Keycode::V, 0x57 => Keycode::W, 0x58 => Keycode::X,
        0x59 => Keycode::Y, 0x5a => Keycode::Z,
        0x5b => Keycode::LGui,
        0x70 => Keycode::F1, 0x71 => Keycode::F2, 0x72 => Keycode::F3, 0x73 => Keycode::F4,
        0x74 => Keycode::F5, 0x75 => Keycode::F6, 0x76 => Keycode::F7, 0x77 => Keycode::F8,
        0x78 => Keycode::F9, 0x79 => Keycode::F10, 0x7a => Keycode::F11, 0x7b => Keycode::F12,
        0x7c => Keycode::F13, 0x7d => Keycode::F14, 0x7e => Keycode::F15, 0x7f => Keycode::F16,
        0x80 => Keycode::F17, 0x81 => Keycode::F18, 0x82 => Keycode::F19, 0x83 => Keycode::F20,
        0x84 => Keycode::F21, 0x85 => Keycode::F22, 0x86 => Keycode::F23, 0x87 => Keycode::F24,
        0xba => Keycode::Semicolon,
        0xbc => Keycode::Comma,
        0xbd => Keycode::Minus,
        0xbe => Keycode::Period,
        0xbb => Keycode::Equals,
        0xbf => Keycode::Slash,
        0xdc => Keycode::Backslash,
        0xdb => Keycode::LeftBracket,
        0xdd => Keycode::RightBracket,
        0xc0 => Keycode::Backquote,
        0xe2 => Keycode::Copy,
        0xe3 => Keycode::Cut,
        0xe4 => Keycode::Paste,
        _ => return None,
    })
}

fn parse_key_codes(value: &str) -> Option<[i32; 10]> {
    let values = value
        .split(',')
        .map(str::trim)
        .map(str::parse::<i32>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    values.try_into().ok()
}

fn state_path(rom: &Path) -> Result<PathBuf, String> {
    let root = if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        PathBuf::from(local).join("PeaceEmu")
    } else if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
        PathBuf::from(data).join("PeaceEmu")
    } else if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home).join(".local/share/PeaceEmu")
    } else {
        return Err("No writable user data directory is available".to_owned());
    };
    let name = rom
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "ROM filename is not valid UTF-8".to_owned())?;
    Ok(root.join("saves/gba").join(format!("{name}.state")))
}

fn silent_audio() -> DynAudioInterface {
    NullAudio::new()
}

fn create_audio(
    audio: &sdl2::AudioSubsystem,
) -> (DynAudioInterface, Option<(AudioQueue<i16>, rustboyadvance_utils::audio::SampleConsumer)>) {
    let desired = AudioSpecDesired {
        freq: Some(44_100),
        channels: Some(2),
        samples: Some(1024),
    };
    let Ok(device) = audio.open_queue::<i16, _>(None, &desired) else {
        eprintln!("No usable audio output; starting GBA in silent mode.");
        return (silent_audio(), None);
    };
    let (interface, consumer) = SimpleAudioInterface::create_channel(44_100, Some(32_768));
    device.resume();
    let interface: DynAudioInterface = interface;
    (interface, Some((device, consumer)))
}

fn queue_audio(
    device: &AudioQueue<i16>,
    consumer: &mut rustboyadvance_utils::audio::SampleConsumer,
    muted: bool,
) {
    let mut samples = Vec::with_capacity(4096);
    while let Some(sample) = consumer.try_pop() {
        samples.push(if muted { 0 } else { sample });
        if samples.len() >= 8192 {
            break;
        }
    }
    if !samples.is_empty() {
        // Drop old queued samples if the host cannot keep up; bounded latency
        // is more useful for interactive emulation than delayed audio.
        if device.size() > 65_536 {
            device.clear();
        }
        if let Err(error) = device.queue_audio(&samples) {
            eprintln!("Could not queue GBA audio: {error}");
        }
    }
}

fn send_event(event: &str) {
    println!("{event}");
    let _ = std::io::stdout().flush();
}

fn present_frame(
    canvas: &mut Canvas<Window>,
    texture: &mut Texture<'_>,
    pixels: &[u32],
    rgb: &mut [u8],
) -> Result<(), String> {
    for (pixel, output) in pixels.iter().zip(rgb.chunks_exact_mut(3)) {
        output[0] = (pixel >> 16) as u8;
        output[1] = (pixel >> 8) as u8;
        output[2] = *pixel as u8;
    }
    texture
        .update(None, rgb, DISPLAY_WIDTH * 3)
        .map_err(|error| error.to_string())?;
    canvas.clear();
    canvas.copy(texture, None, None)?;
    canvas.present();
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("PeaceEmu GBA module: {error}");
        send_event(&format!("ERROR {error}"));
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let rom = args
        .next()
        .map(PathBuf::from)
        .ok_or_else(|| "Usage: peaceemu-gba-desktop <rom.gba> [--keys <10 virtual-key-codes>]".to_owned())?;
    if !rom.is_file() {
        return Err(format!("ROM not found: {}", rom.display()));
    }

    let mut key_codes = DEFAULT_KEYS;
    let rest = args.collect::<Vec<_>>();
    if let Some(index) = rest.iter().position(|arg| arg == "--keys") {
        if let Some(value) = rest.get(index + 1) {
            key_codes = parse_key_codes(value)
                .ok_or_else(|| "--keys expects exactly ten comma-separated virtual-key codes".to_owned())?;
        }
    }
    let mut mapped_keys = key_codes.map(key_from_vk);

    let cartridge = GamepakBuilder::new()
        .file(&rom)
        .build()
        .map_err(|error| format!("Could not load GBA cartridge: {error}"))?;

    // Commercial BIOS firmware is not redistributed. The core supports BIOS-less
    // startup, so the module uses its documented skip_bios path instead.
    let bios = vec![0_u8; 16 * 1024].into_boxed_slice();
    let sdl = sdl2::init()?;
    let video = sdl.video()?;
    let audio_subsystem = sdl.audio().ok();
    let (audio, mut audio_output) = match audio_subsystem.as_ref() {
        Some(audio) => create_audio(audio),
        None => {
            eprintln!("SDL audio subsystem unavailable; starting GBA in silent mode.");
            (silent_audio(), None)
        }
    };
    let mut gba = GameBoyAdvance::new(bios, cartridge, audio);
    gba.skip_bios();

    let window = video
        .window(
            "PeaceEmu · Game Boy Advance",
            DISPLAY_WIDTH as u32 * 3,
            DISPLAY_HEIGHT as u32 * 3,
        )
        .position_centered()
        .resizable()
        .build()
        .map_err(|error| format!("Could not create GBA window: {error}"))?;
    let mut canvas = window
        .into_canvas()
        .build()
        .map_err(|error| format!("Could not create GBA renderer: {error}"))?;
    canvas
        .set_logical_size(DISPLAY_WIDTH as u32, DISPLAY_HEIGHT as u32)
        .map_err(|error| format!("Could not set GBA display scaling: {error}"))?;
    let texture_creator = canvas.texture_creator();
    let mut texture = texture_creator
        .create_texture_streaming(
            PixelFormatEnum::RGB24,
            DISPLAY_WIDTH as u32,
            DISPLAY_HEIGHT as u32,
        )
        .map_err(|error| format!("Could not create GBA frame texture: {error}"))?;
    let mut event_pump = sdl.event_pump()?;
    let mut rgb_buffer = vec![0_u8; DISPLAY_WIDTH * DISPLAY_HEIGHT * 3];

    let (sender, receiver) = mpsc::channel::<String>();
    thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            match line {
                Ok(command) if command.len() <= 256 => {
                    if sender.send(command).is_err() {
                        return;
                    }
                }
                Ok(_) => eprintln!("Ignoring oversized host command"),
                Err(error) => {
                    eprintln!("Host command pipe closed: {error}");
                    break;
                }
            }
        }
        // If PeaceEmu exits unexpectedly and closes stdin, do not leave an
        // orphaned emulator window running in the background.
        let _ = sender.send("QUIT".to_owned());
    });

    let mut pressed_keys = HashSet::new();
    let mut paused = false;
    let mut running = true;
    let mut fullscreen = false;
    let mut turbo_speed = 4.0_f32;
    let mut turbo_enabled = false;
    let mut turbo_mute_audio = false;
    let mut last_frame = Instant::now();
    let mut frame_dirty = true;
    let mut frame_due = Duration::from_secs_f64(1.0 / 59.7275);

    send_event("EVENT|STATE|RUNNING");
    while running {
        for event in event_pump.poll_iter() {
            match event {
                Event::Quit { .. } => running = false,
                Event::KeyDown { keycode: Some(key), repeat: false, .. } => {
                    if key == Keycode::F11 {
                        fullscreen = !fullscreen;
                        canvas.window_mut().set_fullscreen(if fullscreen {
                            FullscreenType::Desktop
                        } else {
                            FullscreenType::Off
                        })?;
                        send_event(if fullscreen { "FULLSCREEN 1" } else { "FULLSCREEN 0" });
                    } else {
                        pressed_keys.insert(key);
                    }
                }
                Event::KeyUp { keycode: Some(key), .. } => {
                    pressed_keys.remove(&key);
                }
                Event::Window { win_event: sdl2::event::WindowEvent::FocusLost, .. } => {
                    pressed_keys.clear();
                }
                _ => {}
            }
        }

        while let Ok(command) = receiver.try_recv() {
            let mut parts = command.split_whitespace();
            match parts.next().unwrap_or("") {
                "PAUSE" => {
                    paused = true;
                    send_event("EVENT|STATE|PAUSED");
                }
                "RESUME" => {
                    paused = false;
                    send_event("EVENT|STATE|RUNNING");
                    last_frame = Instant::now();
                }
                "QUIT" => {
                    running = false;
                    send_event("EVENT|STATE|CLOSED");
                }
                "FULLSCREEN" => {
                    fullscreen = !fullscreen;
                    canvas.window_mut().set_fullscreen(if fullscreen {
                        FullscreenType::Desktop
                    } else {
                        FullscreenType::Off
                    })?;
                    send_event(if fullscreen { "FULLSCREEN 1" } else { "FULLSCREEN 0" });
                }
                "TOGGLE_TURBO" => {
                    turbo_enabled = !turbo_enabled;
                    let effective_speed = if turbo_enabled { turbo_speed } else { 1.0 };
                    frame_due = Duration::from_secs_f64(1.0 / (59.7275 * f64::from(effective_speed)));
                }
                "TURBO_SPEED" => {
                    if let Some(value) = parts.next().and_then(|v| v.parse::<f32>().ok()) {
                        turbo_speed = value.clamp(0.5, 4.0);
                        let effective_speed = if turbo_enabled { turbo_speed } else { 1.0 };
                        frame_due = Duration::from_secs_f64(1.0 / (59.7275 * f64::from(effective_speed)));
                    }
                }
                "KEYS" => {
                    if let Some(value) = parts.next() {
                        if let Some(codes) = parse_key_codes(value) {
                            key_codes = codes;
                            mapped_keys = key_codes.map(key_from_vk);
                        }
                    }
                }
                "SAVE_STATE" => match gba.save_state() {
                    Ok(bytes) => match state_path(&rom).and_then(|path| {
                        if let Some(parent) = path.parent() {
                            std::fs::create_dir_all(parent)
                                .map_err(|error| format!("Could not create save-state directory: {error}"))?;
                        }
                        std::fs::write(path, bytes)
                            .map_err(|error| format!("Could not write save state: {error}"))
                    }) {
                        Ok(()) => send_event("EVENT|SAVE_STATE|OK"),
                        Err(error) => send_event(&format!("ERROR {error}")),
                    },
                    Err(error) => send_event(&format!("ERROR Could not encode save state: {error}")),
                },
                "LOAD_STATE" => match state_path(&rom)
                    .and_then(|path| std::fs::read(path).map_err(|error| format!("Could not read save state: {error}")))
                    .and_then(|bytes| gba.restore_state(&bytes).map_err(|error| format!("Could not restore save state: {error}")))
                {
                    Ok(()) => send_event("EVENT|LOAD_STATE|OK"),
                    Err(error) => send_event(&format!("ERROR {error}")),
                },
                "RESET" => {
                    gba.soft_reset();
                    gba.skip_bios();
                    send_event("EVENT|RESET|OK");
                },
                "TURBO_MUTE_AUDIO" => {
                    turbo_mute_audio = parts.next().is_some_and(|value| value == "1");
                }
                _ => eprintln!("Ignoring unknown host command: {command}"),
            }
        }

        if !running {
            break;
        }
        if !paused {
            let now = Instant::now();
            if now.duration_since(last_frame) >= frame_due {
                let key_state = gba.get_key_state_mut();
                *key_state = KEYINPUT_ALL_RELEASED;
                for (index, key) in mapped_keys.iter().enumerate() {
                    if key.is_some_and(|key| pressed_keys.contains(&key)) {
                        *key_state &= !(1 << index);
                    }
                }
                gba.frame();
                if let Some((device, consumer)) = audio_output.as_mut() {
                    queue_audio(device, consumer, turbo_mute_audio);
                }
                last_frame = now;
                frame_dirty = true;
            }
        } else {
            thread::sleep(Duration::from_millis(8));
        }

        if frame_dirty {
            present_frame(&mut canvas, &mut texture, gba.get_frame_buffer(), &mut rgb_buffer)?;
            frame_dirty = false;
        } else if !paused {
            thread::sleep(Duration::from_millis(1));
        }
    }

    send_event("EVENT|STATE|CLOSED");
    Ok(())
}
