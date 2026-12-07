use ghostengine::prelude::{Color, DesktopHost, Framebuffer, HostEvent, HostRunControl};
use rustboyadvance_core::prelude::{
    DynAudioInterface, GameBoyAdvance, GamepakBuilder, NullAudio, SimpleAudioInterface,
    DISPLAY_HEIGHT, DISPLAY_WIDTH,
};
use rustboyadvance_core::keypad::KEYINPUT_ALL_RELEASED;
use rustboyadvance_utils::Consumer;
use sdl2::audio::{AudioQueue, AudioSpecDesired};
use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

static NEXT_STATE_TEMP_ID: AtomicU64 = AtomicU64::new(0);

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

fn key_from_vk(code: i32) -> Option<&'static str> {
    Some(match code {
        0x08 => "Backspace",
        0x09 => "Tab",
        0x0d => "Enter",
        0x10 => "ShiftLeft",
        0x11 => "ControlLeft",
        0x12 => "AltLeft",
        0x1b => "Escape",
        0x20 => "Space",
        0x21 => "PageUp",
        0x22 => "PageDown",
        0x23 => "End",
        0x24 => "Home",
        0x25 => "ArrowLeft",
        0x26 => "ArrowUp",
        0x27 => "ArrowRight",
        0x28 => "ArrowDown",
        0x2d => "Insert",
        0x2e => "Delete",
        0x30 => "Digit0", 0x31 => "Digit1", 0x32 => "Digit2", 0x33 => "Digit3",
        0x34 => "Digit4", 0x35 => "Digit5", 0x36 => "Digit6", 0x37 => "Digit7",
        0x38 => "Digit8", 0x39 => "Digit9",
        0x41 => "KeyA", 0x42 => "KeyB", 0x43 => "KeyC", 0x44 => "KeyD",
        0x45 => "KeyE", 0x46 => "KeyF", 0x47 => "KeyG", 0x48 => "KeyH",
        0x49 => "KeyI", 0x4a => "KeyJ", 0x4b => "KeyK", 0x4c => "KeyL",
        0x4d => "KeyM", 0x4e => "KeyN", 0x4f => "KeyO", 0x50 => "KeyP",
        0x51 => "KeyQ", 0x52 => "KeyR", 0x53 => "KeyS", 0x54 => "KeyT",
        0x55 => "KeyU", 0x56 => "KeyV", 0x57 => "KeyW", 0x58 => "KeyX",
        0x59 => "KeyY", 0x5a => "KeyZ",
        0x5b => "SuperLeft",
        0x70 => "F1", 0x71 => "F2", 0x72 => "F3", 0x73 => "F4",
        0x74 => "F5", 0x75 => "F6", 0x76 => "F7", 0x77 => "F8",
        0x78 => "F9", 0x79 => "F10", 0x7a => "F11", 0x7b => "F12",
        0x7c => "F13", 0x7d => "F14", 0x7e => "F15", 0x7f => "F16",
        0x80 => "F17", 0x81 => "F18", 0x82 => "F19", 0x83 => "F20",
        0x84 => "F21", 0x85 => "F22", 0x86 => "F23", 0x87 => "F24",
        0xba => "Semicolon",
        0xbc => "Comma",
        0xbd => "Minus",
        0xbe => "Period",
        0xbb => "Equal",
        0xbf => "Slash",
        0xdc => "Backslash",
        0xdb => "BracketLeft",
        0xdd => "BracketRight",
        0xc0 => "Backquote",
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

fn save_data_root() -> Result<PathBuf, String> {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        Ok(PathBuf::from(local).join("PeaceEmu"))
    } else if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
        Ok(PathBuf::from(data).join("PeaceEmu"))
    } else if let Some(home) = std::env::var_os("HOME") {
        Ok(PathBuf::from(home).join(".local/share/PeaceEmu"))
    } else {
        Err("No writable user data directory is available".to_owned())
    }
}

/// Stable, non-cryptographic identity for isolating per-ROM save-state files.
/// FNV-1a is used only as a filename discriminator, never as a security check.
fn rom_fingerprint(rom: &Path) -> Result<u64, String> {
    let mut file = std::fs::File::open(rom)
        .map_err(|error| format!("Could not open ROM for save-state identity: {error}"))?;
    let mut buffer = [0_u8; 64 * 1024];
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;

    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("Could not fingerprint ROM: {error}"))?;
        if read == 0 {
            break;
        }
        for byte in &buffer[..read] {
            hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    Ok(hash)
}

const MAX_STATE_FILE_COMPONENT_BYTES: usize = 255;
const STATE_FILE_SUFFIX_BYTES: usize = 1 + 16 + ".state".len();

fn truncate_file_component(name: &str, max_bytes: usize) -> &str {
    let mut end = name.len().min(max_bytes);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

fn state_path_in(root: &Path, rom: &Path, fingerprint: u64) -> Result<PathBuf, String> {
    let name = rom
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "ROM filename is not valid UTF-8".to_owned())?;
    let max_name_bytes = MAX_STATE_FILE_COMPONENT_BYTES.saturating_sub(STATE_FILE_SUFFIX_BYTES);
    let name = truncate_file_component(name, max_name_bytes);
    Ok(root
        .join("saves/gba")
        .join(format!("{name}-{fingerprint:016x}.state")))
}

/// Path used by releases before ROM-specific save-state identities were added.
fn legacy_state_path_in(root: &Path, rom: &Path) -> Result<PathBuf, String> {
    let name = rom
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "ROM filename is not valid UTF-8".to_owned())?;
    Ok(root.join("saves/gba").join(format!("{name}.state")))
}

fn save_state_paths(
    rom: &Path,
    fingerprint: &Result<u64, String>,
) -> Result<(PathBuf, PathBuf), String> {
    let fingerprint = *fingerprint.as_ref().map_err(|error| error.clone())?;
    let root = save_data_root()?;
    Ok((
        state_path_in(&root, rom, fingerprint)?,
        legacy_state_path_in(&root, rom)?,
    ))
}

const MAX_SAVE_STATE_BYTES: usize = 16 * 1024 * 1024;

fn read_save_state_file(path: &Path) -> std::io::Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take((MAX_SAVE_STATE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_SAVE_STATE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("save state exceeds the {MAX_SAVE_STATE_BYTES}-byte limit"),
        ));
    }
    Ok(bytes)
}

fn load_state_bytes(current: &Path, legacy: &Path) -> Result<Vec<u8>, String> {
    match read_save_state_file(current) {
        Ok(bytes) => Ok(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            read_save_state_file(legacy).map_err(|error| {
                format!("Could not read save state {}: {error}", legacy.display())
            })
        }
        Err(error) => Err(format!(
            "Could not read save state {}: {error}",
            current.display()
        )),
    }
}

#[cfg(not(windows))]
fn replace_state_file(temporary_path: &Path, destination: &Path) -> std::io::Result<()> {
    std::fs::rename(temporary_path, destination)
}

#[cfg(windows)]
fn replace_state_file(temporary_path: &Path, destination: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let source = temporary_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let target = destination
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();

    // MoveFileExW with REPLACE_EXISTING is the Windows equivalent of the
    // same-volume atomic rename used by Unix. WRITE_THROUGH asks the OS to
    // complete the move before returning.
    let succeeded = unsafe {
        MoveFileExW(
            source.as_ptr(),
            target.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if succeeded == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn write_state_atomically(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("Could not create save-state directory: {error}"))?;

    // Keep the temporary component short even when the ROM basename is near
    // the filesystem's per-component length limit.
    let (temporary_path, mut file) = loop {
        let candidate = parent.join(format!(
            ".peaceemu-state-{}-{}.tmp",
            std::process::id(),
            NEXT_STATE_TEMP_ID.fetch_add(1, Ordering::Relaxed),
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => break (candidate, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!("Could not create temporary save state: {error}"));
            }
        }
    };

    if let Err(error) = file.write_all(bytes) {
        drop(file);
        let _ = std::fs::remove_file(&temporary_path);
        return Err(format!("Could not write temporary save state: {error}"));
    }
    if let Err(error) = file.sync_all() {
        drop(file);
        let _ = std::fs::remove_file(&temporary_path);
        return Err(format!("Could not flush temporary save state: {error}"));
    }
    drop(file);

    if let Err(error) = replace_state_file(&temporary_path, path) {
        let _ = std::fs::remove_file(&temporary_path);
        return Err(format!("Could not atomically replace save state: {error}"));
    }
    Ok(())
}

fn next_frame_delay(
    deadline: &mut Instant,
    frame_period: Duration,
    now: Instant,
) -> Duration {
    *deadline += frame_period;
    if *deadline < now {
        // Do not accumulate lateness or add another full frame of sleep after
        // a slow frame. The next iteration can immediately catch up.
        *deadline = now;
    }
    deadline.saturating_duration_since(now)
}

fn silent_audio() -> DynAudioInterface {
    NullAudio::new()
}

fn create_audio(
    audio: &sdl2::AudioSubsystem,
) -> (
    DynAudioInterface,
    Option<(AudioQueue<i16>, rustboyadvance_utils::audio::SampleConsumer)>,
) {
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

fn present_frame(target: &mut Framebuffer, pixels: &[u32]) {
    let width = target.width();
    let height = target.height();
    if width == 0 || height == 0 {
        return;
    }

    target.clear(Color::BLACK);
    let scale = (width as f64 / DISPLAY_WIDTH as f64)
        .min(height as f64 / DISPLAY_HEIGHT as f64);
    let output_width = ((DISPLAY_WIDTH as f64 * scale).round() as u32).clamp(1, width);
    let output_height = ((DISPLAY_HEIGHT as f64 * scale).round() as u32).clamp(1, height);
    let offset_x = (width - output_width) / 2;
    let offset_y = (height - output_height) / 2;
    let destination = target.pixels_mut();

    for y in 0..output_height {
        let source_y = (u64::from(y) * u64::from(DISPLAY_HEIGHT as u32)
            / u64::from(output_height)) as usize;
        let destination_row = ((offset_y + y) * width + offset_x) as usize;
        for x in 0..output_width {
            let source_x = (u64::from(x) * u64::from(DISPLAY_WIDTH as u32)
                / u64::from(output_width)) as usize;
            let pixel = pixels[source_y * DISPLAY_WIDTH + source_x];
            destination[destination_row + x as usize] = Color::rgb(
                (pixel >> 16) as u8,
                (pixel >> 8) as u8,
                pixel as u8,
            );
        }
    }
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
        .ok_or_else(|| "Usage: peaceemu-gba-desktop <rom.gba> --bios <bios.bin> [--keys <10 virtual-key-codes>]".to_owned())?;
    if !rom.is_file() {
        return Err(format!("ROM not found: {}", rom.display()));
    }
    // Fingerprint failures and missing user data directories must not stop
    // gameplay. Save-state paths are resolved only when SAVE_STATE/LOAD_STATE
    // is actually requested.
    let fingerprint = rom_fingerprint(&rom);

    let rest = args.collect::<Vec<_>>();
    let bios_index = rest.iter().position(|arg| arg == "--bios")
        .ok_or_else(|| "A user-supplied GBA BIOS is required (--bios <path>)".to_owned())?;
    let bios_path = rest.get(bios_index + 1)
        .map(PathBuf::from)
        .ok_or_else(|| "--bios requires a file path".to_owned())?;
    let bios_metadata = std::fs::metadata(&bios_path)
        .map_err(|error| format!("Could not inspect GBA BIOS: {error}"))?;
    if !bios_metadata.is_file() || bios_metadata.len() != 16 * 1024 {
        return Err("Invalid GBA BIOS: expected a regular 16 KiB file.".to_owned());
    }
    let bios = std::fs::read(&bios_path)
        .map_err(|error| format!("Could not read GBA BIOS: {error}"))?;
    if bios.len() != 16 * 1024 {
        return Err("Invalid GBA BIOS: expected exactly 16384 bytes.".to_owned());
    }

    let mut key_codes = DEFAULT_KEYS;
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

    // The BIOS is supplied by the user and is never bundled or transmitted.
    let sdl = sdl2::init()?;
    let audio_subsystem = sdl.audio().ok();
    let (audio, mut audio_output) = match audio_subsystem.as_ref() {
        Some(audio) => create_audio(audio),
        None => {
            eprintln!("Audio subsystem unavailable; starting GBA in silent mode.");
            (silent_audio(), None)
        }
    };
    let mut gba = GameBoyAdvance::new(bios.into_boxed_slice(), cartridge, audio);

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
        let _ = sender.send("QUIT".to_owned());
    });

    let mut pressed_keys = HashSet::<String>::new();
    let mut paused = false;
    let mut running = true;
    let mut turbo_speed = 4.0_f32;
    let mut turbo_enabled = false;
    let mut turbo_mute_audio = false;
    let mut fullscreen_toggle_requested = false;
    let mut frame_due = Duration::from_secs_f64(1.0 / 59.7275);
    let mut next_frame_deadline = Instant::now();

    send_event("EVENT|STATE|RUNNING");
    DesktopHost::run_with_host_events_control(
        "PeaceEmu · Game Boy Advance",
        DISPLAY_WIDTH as u32 * 3,
        DISPLAY_HEIGHT as u32 * 3,
        move |framebuffer, events, _clipboard| {
            for event in events {
                match event {
                    HostEvent::CloseRequested => running = false,
                    HostEvent::FocusChanged { focused: false } => pressed_keys.clear(),
                    HostEvent::Input(input) => {
                        for key_event in input.key_events {
                            if key_event.pressed {
                                pressed_keys.insert(key_event.physical_key);
                            } else {
                                pressed_keys.remove(&key_event.physical_key);
                            }
                        }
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
                        next_frame_deadline = Instant::now();
                        send_event("EVENT|STATE|RUNNING");
                    }
                    "QUIT" => {
                        running = false;
                        send_event("EVENT|STATE|CLOSED");
                    }
                    // GhostEngine owns fullscreen globally; F11 is handled by
                    // its native host rather than by a module-specific window.
                    "FULLSCREEN" => fullscreen_toggle_requested = true,
                    "TOGGLE_TURBO" => {
                        turbo_enabled = !turbo_enabled;
                        let speed = if turbo_enabled { turbo_speed } else { 1.0 };
                        frame_due = Duration::from_secs_f64(1.0 / (59.7275 * f64::from(speed)));
                        next_frame_deadline = Instant::now();
                    }
                    "TURBO_SPEED" => {
                        if let Some(value) = parts.next().and_then(|v| v.parse::<f32>().ok()) {
                            turbo_speed = value.clamp(0.5, 4.0);
                            let speed = if turbo_enabled { turbo_speed } else { 1.0 };
                            frame_due = Duration::from_secs_f64(1.0 / (59.7275 * f64::from(speed)));
                            next_frame_deadline = Instant::now();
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
                        Ok(bytes) => match save_state_paths(&rom, &fingerprint)
                            .and_then(|(path, _)| write_state_atomically(&path, &bytes))
                        {
                            Ok(()) => send_event("EVENT|SAVE_STATE|OK"),
                            Err(error) => send_event(&format!("ERROR {error}")),
                        },
                        Err(error) => send_event(&format!("ERROR Could not encode save state: {error}")),
                    },
                    "LOAD_STATE" => match save_state_paths(&rom, &fingerprint)
                        .and_then(|(current, legacy)| load_state_bytes(&current, &legacy))
                        .and_then(|bytes| gba.restore_state(&bytes).map_err(|error| format!("Could not restore save state: {error}")))
                    {
                        Ok(()) => send_event("EVENT|LOAD_STATE|OK"),
                        Err(error) => send_event(&format!("ERROR {error}")),
                    },
                    "RESET" => {
                        // Reset the CPU so it restarts through the imported BIOS.
                        gba.soft_reset();
                        send_event("EVENT|RESET|OK");
                    }
                    "TURBO_MUTE_AUDIO" => {
                        turbo_mute_audio = parts.next().is_some_and(|value| value == "1");
                    }
                    _ => eprintln!("Ignoring unknown host command: {command}"),
                }
            }

            if !running {
                return HostRunControl::Exit;
            }

            if !paused {
                let key_state = gba.get_key_state_mut();
                *key_state = KEYINPUT_ALL_RELEASED;
                for (index, key) in mapped_keys.iter().enumerate() {
                    if key.is_some_and(|key| pressed_keys.contains(key)) {
                        *key_state &= !(1 << index);
                    }
                }
                gba.frame();
                if let Some((device, consumer)) = audio_output.as_mut() {
                    queue_audio(device, consumer, turbo_mute_audio);
                }
            }

            present_frame(framebuffer, gba.get_frame_buffer());
            if fullscreen_toggle_requested {
                fullscreen_toggle_requested = false;
                HostRunControl::ToggleFullscreen
            } else if paused {
                HostRunControl::RedrawAfter(Duration::from_millis(25))
            } else {
                let now = Instant::now();
                let delay = next_frame_delay(&mut next_frame_deadline, frame_due, now);
                HostRunControl::RedrawAfter(delay)
            }
        },
    )
    .map_err(|error| format!("GhostEngine desktop host failed: {error}"))?;

    send_event("EVENT|STATE|CLOSED");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        key_from_vk, legacy_state_path_in, load_state_bytes, next_frame_delay, parse_key_codes,
        rom_fingerprint, state_path_in, write_state_atomically, DEFAULT_KEYS,
    };
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    static NEXT_TEST_FILE: AtomicUsize = AtomicUsize::new(0);

    fn temp_path(label: &str) -> PathBuf {
        let id = NEXT_TEST_FILE.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("peaceemu-gba-desktop-{label}-{}-{id}", std::process::id()))
    }

    #[test]
    fn frame_deadline_subtracts_work_time_instead_of_waiting_a_full_period() {
        let start = Instant::now();
        let mut deadline = start;

        let delay = next_frame_delay(
            &mut deadline,
            Duration::from_millis(16),
            start + Duration::from_millis(5),
        );

        assert_eq!(deadline, start + Duration::from_millis(16));
        assert_eq!(delay, Duration::from_millis(11));
    }

    #[test]
    fn late_frame_does_not_accumulate_scheduler_drift() {
        let start = Instant::now();
        let mut deadline = start;

        let delay = next_frame_delay(
            &mut deadline,
            Duration::from_millis(16),
            start + Duration::from_millis(20),
        );

        assert_eq!(deadline, start + Duration::from_millis(20));
        assert_eq!(delay, Duration::ZERO);

        let next_delay = next_frame_delay(
            &mut deadline,
            Duration::from_millis(16),
            start + Duration::from_millis(21),
        );
        assert_eq!(next_delay, Duration::from_millis(15));
    }

    #[test]
    fn default_key_mapping_matches_physical_key_identities() {
        let mapped = DEFAULT_KEYS.map(key_from_vk);
        assert_eq!(
            mapped,
            [
                Some("KeyZ"),
                Some("KeyX"),
                Some("Space"),
                Some("Enter"),
                Some("ArrowRight"),
                Some("ArrowLeft"),
                Some("ArrowUp"),
                Some("ArrowDown"),
                Some("KeyS"),
                Some("KeyA"),
            ]
        );
    }

    #[test]
    fn invalid_or_incomplete_key_profiles_are_rejected() {
        assert!(parse_key_codes("1,2,3").is_none());
        assert!(parse_key_codes("1,2,3,4,5,6,7,8,9,nope").is_none());
        assert!(parse_key_codes("1,2,3,4,5,6,7,8,9,10,11").is_none());
    }
    #[test]
    fn save_state_writes_atomically_replace_existing_data_and_leave_no_temp_files() {
        let root = temp_path("atomic-save-directory");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("game.state");

        write_state_atomically(&path, b"old complete state").unwrap();
        write_state_atomically(&path, b"new complete state").unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), b"new complete state");
        let entries = std::fs::read_dir(&root).unwrap().count();
        assert_eq!(entries, 1, "temporary state files must be removed after commit");

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn save_state_paths_separate_roms_with_the_same_filename() {
        let root = PathBuf::from("test-save-root");
        let rom = PathBuf::from("games/overlap/game.gba");

        let first = state_path_in(&root, &rom, 0x1111).unwrap();
        let second = state_path_in(&root, &rom, 0x2222).unwrap();
        let legacy = legacy_state_path_in(&root, &rom).unwrap();

        assert_ne!(first, second);
        assert!(first.ends_with("game.gba-0000000000001111.state"));
        assert!(second.ends_with("game.gba-0000000000002222.state"));
        assert!(legacy.ends_with("game.gba.state"));
    }

    #[test]
    fn long_utf8_rom_names_produce_valid_bounded_save_state_components() {
        let root = PathBuf::from("test-save-root");
        let long_name = format!("{}é.gba", "r".repeat(231));
        let rom = PathBuf::from("games").join(long_name);

        let path = state_path_in(&root, &rom, 0x1234).unwrap();
        let component = path.file_name().unwrap().to_str().unwrap();

        assert!(component.len() <= 255);
        assert!(component.starts_with(&"r".repeat(231)));
        assert!(!component.contains('é'), "truncation must not split a UTF-8 code point");
        assert!(component.ends_with("-0000000000001234.state"));
    }

    #[test]
    fn rom_fingerprint_is_deterministic_and_changes_with_rom_content() {
        let path = temp_path("fingerprint.gba");
        std::fs::write(&path, b"first ROM contents").unwrap();

        let first = rom_fingerprint(&path).unwrap();
        assert_eq!(first, rom_fingerprint(&path).unwrap());

        std::fs::write(&path, b"different ROM contents").unwrap();
        let second = rom_fingerprint(&path).unwrap();
        assert_ne!(first, second);

        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn oversized_current_save_state_is_rejected_without_legacy_fallback() {
        let current = temp_path("oversized-current.state");
        let legacy = temp_path("oversized-legacy.state");
        std::fs::write(&current, vec![0; MAX_SAVE_STATE_BYTES + 1]).unwrap();
        std::fs::write(&legacy, b"legacy state").unwrap();

        let error = load_state_bytes(&current, &legacy).unwrap_err();
        assert!(error.contains("exceeds the"));
        assert!(error.contains(&current.display().to_string()));

        std::fs::remove_file(current).unwrap();
        std::fs::remove_file(legacy).unwrap();
    }

    #[test]
    fn save_state_loading_prefers_rom_specific_file_then_falls_back_to_legacy() {
        let current = temp_path("current.state");
        let legacy = temp_path("legacy.state");
        std::fs::write(&legacy, b"legacy state").unwrap();

        assert_eq!(load_state_bytes(&current, &legacy).unwrap(), b"legacy state");

        std::fs::write(&current, b"rom-specific state").unwrap();
        assert_eq!(
            load_state_bytes(&current, &legacy).unwrap(),
            b"rom-specific state",
        );

        std::fs::remove_file(current).unwrap();
        std::fs::remove_file(legacy).unwrap();
    }

}
