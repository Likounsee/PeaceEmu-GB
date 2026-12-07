use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use minifb::{Key, Scale, Window, WindowOptions};
use rustboyadvance_core::prelude::{
    DynAudioInterface, GameBoyAdvance, GamepakBuilder, NullAudio, SimpleAudioInterface,
    DISPLAY_HEIGHT, DISPLAY_WIDTH,
};
use rustboyadvance_core::keypad::{KEYINPUT_ALL_RELEASED, Keys};
use rustboyadvance_utils::Consumer;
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

fn key_from_vk(code: i32) -> Option<Key> {
    Some(match code {
        0x25 => Key::Left,
        0x26 => Key::Up,
        0x27 => Key::Right,
        0x28 => Key::Down,
        0x20 => Key::Space,
        0x0d => Key::Enter,
        0x1b => Key::Escape,
        0x30 => Key::Key0, 0x31 => Key::Key1, 0x32 => Key::Key2,
        0x33 => Key::Key3, 0x34 => Key::Key4, 0x35 => Key::Key5,
        0x36 => Key::Key6, 0x37 => Key::Key7, 0x38 => Key::Key8,
        0x39 => Key::Key9,
        0x41 => Key::A, 0x42 => Key::B, 0x43 => Key::C, 0x44 => Key::D,
        0x45 => Key::E, 0x46 => Key::F, 0x47 => Key::G, 0x48 => Key::H,
        0x49 => Key::I, 0x4a => Key::J, 0x4b => Key::K, 0x4c => Key::L,
        0x4d => Key::M, 0x4e => Key::N, 0x4f => Key::O, 0x50 => Key::P,
        0x51 => Key::Q, 0x52 => Key::R, 0x53 => Key::S, 0x54 => Key::T,
        0x55 => Key::U, 0x56 => Key::V, 0x57 => Key::W, 0x58 => Key::X,
        0x59 => Key::Y, 0x5a => Key::Z,
        0x70 => Key::F1, 0x71 => Key::F2, 0x72 => Key::F3, 0x73 => Key::F4,
        0x74 => Key::F5, 0x75 => Key::F6, 0x76 => Key::F7, 0x77 => Key::F8,
        0x78 => Key::F9, 0x79 => Key::F10, 0x7a => Key::F11, 0x7b => Key::F12,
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

fn create_audio() -> (DynAudioInterface, Option<cpal::Stream>) {
    let host = cpal::default_host();
    let Some(device) = host.default_output_device() else {
        eprintln!("No audio output device; using silent audio.");
        return (NullAudio::new(), None);
    };
    let Ok(config) = device.default_output_config() else {
        eprintln!("No supported audio output config; using silent audio.");
        return (NullAudio::new(), None);
    };
    if config.sample_format() != cpal::SampleFormat::F32 || config.channels() != 2 {
        eprintln!("Audio device must expose stereo f32 output; using silent audio.");
        return (NullAudio::new(), None);
    }

    let (audio, mut consumer) =
        SimpleAudioInterface::create_channel(config.sample_rate().0 as i32, Some(16_384));
    let stream_config = config.config();
    let stream = device.build_output_stream(
        &stream_config,
        move |output: &mut [f32], _| {
            for sample in output {
                *sample = consumer.try_pop().unwrap_or(0) as f32 / 32_768.0;
            }
        },
        |error| eprintln!("GBA audio stream error: {error}"),
        None,
    );
    match stream {
        Ok(stream) => {
            let audio: DynAudioInterface = audio;
            if let Err(error) = stream.play() {
                eprintln!("Could not start GBA audio stream: {error}");
                (NullAudio::new(), None)
            } else {
                (audio, Some(stream))
            }
        }
        Err(error) => {
            eprintln!("Could not create GBA audio stream: {error}");
            (NullAudio::new(), None)
        }
    }
}

fn send_event(event: &str) {
    println!("{event}");
    let _ = std::io::stdout().flush();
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
    let mapped_keys = key_codes.map(key_from_vk);

    let cartridge = GamepakBuilder::new()
        .file(&rom)
        .build()
        .map_err(|error| format!("Could not load GBA cartridge: {error}"))?;

    // Commercial BIOS firmware is not redistributed. The core supports BIOS-less
    // startup, so the module uses its documented skip_bios path instead.
    let bios = vec![0_u8; 16 * 1024].into_boxed_slice();
    let (audio, audio_stream) = create_audio();
    let mut gba = GameBoyAdvance::new(bios, cartridge, audio);
    gba.skip_bios();

    let mut window = Window::new(
        "PeaceEmu · Game Boy Advance",
        DISPLAY_WIDTH,
        DISPLAY_HEIGHT,
        WindowOptions {
            resize: true,
            scale: Scale::X2,
            ..WindowOptions::default()
        },
    )
    .map_err(|error| format!("Could not create GBA window: {error}"))?;
    window.limit_update_rate(Some(Duration::from_micros(16_742)));

    let (sender, receiver) = mpsc::channel::<String>();
    thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            match line {
                Ok(command) if command.len() <= 256 => {
                    if sender.send(command).is_err() {
                        break;
                    }
                }
                Ok(_) => eprintln!("Ignoring oversized host command"),
                Err(error) => {
                    eprintln!("Host command pipe closed: {error}");
                    break;
                }
            }
        }
    });

    let mut paused = false;
    let mut running = true;
    let mut fullscreen = false;
    let mut turbo_speed = 1.0_f32;
    let mut last_frame = Instant::now();

    send_event("READY");
    while running && window.is_open() {
        while let Ok(command) = receiver.try_recv() {
            let mut parts = command.split_whitespace();
            match parts.next().unwrap_or("") {
                "PAUSE" => {
                    paused = true;
                    send_event("PAUSED");
                }
                "RESUME" => {
                    paused = false;
                    send_event("RESUMED");
                }
                "QUIT" => {
                    running = false;
                    send_event("CLOSED");
                }
                "FULLSCREEN" => {
                    fullscreen = !fullscreen;
                    window.set_fullscreen(fullscreen);
                    send_event(if fullscreen { "FULLSCREEN 1" } else { "FULLSCREEN 0" });
                }
                "TURBO_SPEED" => {
                    if let Some(value) = parts.next().and_then(|v| v.parse::<f32>().ok()) {
                        turbo_speed = value.clamp(0.5, 4.0);
                    }
                }
                "KEYS" => {
                    if let Some(value) = parts.next() {
                        if let Some(codes) = parse_key_codes(value) {
                            key_codes = codes;
                            // The key list is resolved once per frame below.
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
                        Ok(()) => send_event("SAVE_STATE_OK"),
                        Err(error) => send_event(&format!("ERROR {error}")),
                    },
                    Err(error) => send_event(&format!("ERROR Could not encode save state: {error}")),
                },
                "LOAD_STATE" => match state_path(&rom)
                    .and_then(|path| std::fs::read(path).map_err(|error| format!("Could not read save state: {error}")))
                    .and_then(|bytes| gba.restore_state(&bytes).map_err(|error| format!("Could not restore save state: {error}")))
                {
                    Ok(()) => send_event("LOAD_STATE_OK"),
                    Err(error) => send_event(&format!("ERROR {error}")),
                },
                "RESET" => {
                    gba.soft_reset();
                    send_event("RESET_OK");
                }
                "TURBO_MUTE_AUDIO" => {}
                _ => eprintln!("Ignoring unknown host command: {command}"),
            }
        }

        if !running {
            break;
        }
        if !paused {
            let now = Instant::now();
            let frame_duration = Duration::from_secs_f64(1.0 / (59.7275 * f64::from(turbo_speed)));
            if now.duration_since(last_frame) >= frame_duration {
                let key_state = gba.get_key_state_mut();
                *key_state = KEYINPUT_ALL_RELEASED;
                for (index, key) in mapped_keys.iter().enumerate() {
                    if let Some(key) = key {
                        if window.is_key_down(*key) {
                            *key_state &= !(1 << index);
                        }
                    }
                }
                gba.frame();
                last_frame = now;
            }
        } else {
            thread::sleep(Duration::from_millis(8));
        }

        window
            .update_with_buffer(gba.get_frame_buffer(), DISPLAY_WIDTH, DISPLAY_HEIGHT)
            .map_err(|error| format!("Could not update GBA frame: {error}"))?;
        let _ = &audio_stream;
    }

    send_event("CLOSED");
    Ok(())
}
