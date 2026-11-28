use crate::settings::SoundTheme;
use crate::settings::{self, AppSettings};
use cpal::traits::{DeviceTrait, HostTrait};
use log::{debug, error, warn};
use rodio::{Decoder, DeviceSinkBuilder, Player};
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Manager};

pub enum SoundType {
    Start,
    Stop,
}

fn resolve_sound_path(
    app: &AppHandle,
    settings: &AppSettings,
    sound_type: SoundType,
) -> Option<PathBuf> {
    let sound_file = get_sound_path(settings, sound_type);
    let base_dir = get_sound_base_dir(settings);
    app.path().resolve(&sound_file, base_dir).ok()
}

fn get_sound_path(settings: &AppSettings, sound_type: SoundType) -> String {
    match (settings.sound_theme, sound_type) {
        (SoundTheme::Custom, SoundType::Start) => "custom_start.wav".to_string(),
        (SoundTheme::Custom, SoundType::Stop) => "custom_stop.wav".to_string(),
        (_, SoundType::Start) => settings.sound_theme.start_path(),
        (_, SoundType::Stop) => settings.sound_theme.stop_path(),
    }
}

fn get_sound_base_dir(settings: &AppSettings) -> tauri::path::BaseDirectory {
    match settings.sound_theme {
        SoundTheme::Custom => tauri::path::BaseDirectory::AppData,
        _ => tauri::path::BaseDirectory::Resource,
    }
}

pub fn play_test_sound(app: &AppHandle, sound_type: SoundType) {
    let settings = settings::get_settings(app);
    if let Some(path) = resolve_sound_path(app, &settings, sound_type) {
        play_sound_blocking(app, &path);
    }
}

/// Play a sound cue if audio feedback is enabled in settings.
pub fn play_sound(app: &AppHandle, sound_type: SoundType) {
    play_sound_while(app, sound_type, &|| true);
}

/// Like [`play_sound`], but cut short (polled every [`CUE_POLL`]) once
/// `keep_going` turns false: a read's start cue stops with the read.
pub fn play_sound_while(app: &AppHandle, sound_type: SoundType, keep_going: &dyn Fn() -> bool) {
    let settings = settings::get_settings(app);
    if !settings.audio_feedback {
        return;
    }
    if let Some(path) = resolve_sound_path(app, &settings, sound_type) {
        if let Err(e) = play_sound_at_path(app, &path, keep_going) {
            error!("Failed to play sound '{}': {}", path.display(), e);
        }
    }
}

fn play_sound_blocking(app: &AppHandle, path: &Path) {
    if let Err(e) = play_sound_at_path(app, path, &|| true) {
        error!("Failed to play sound '{}': {}", path.display(), e);
    }
}

/// How often a playing cue checks whether to stop.
const CUE_POLL: std::time::Duration = std::time::Duration::from_millis(20);

fn play_sound_at_path(
    app: &AppHandle,
    path: &Path,
    keep_going: &dyn Fn() -> bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let settings = settings::get_settings(app);
    let volume = settings.audio_feedback_volume;
    let selected_device = settings.selected_output_device.clone();
    play_audio_file(path, selected_device, volume, keep_going)
}

fn play_audio_file(
    path: &std::path::Path,
    selected_device: Option<String>,
    volume: f32,
    keep_going: &dyn Fn() -> bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let stream_builder = if let Some(device_name) = selected_device {
        if device_name == "Default" {
            debug!("Using default device");
            DeviceSinkBuilder::from_default_device()?
        } else {
            let host = crate::audio_toolkit::get_cpal_host();
            let devices = host.output_devices()?;

            let mut found_device = None;
            for device in devices {
                if device.description()?.name() == device_name {
                    found_device = Some(device);
                    break;
                }
            }

            match found_device {
                Some(device) => DeviceSinkBuilder::from_device(device)?,
                None => {
                    warn!("Device '{}' not found, using default device", device_name);
                    DeviceSinkBuilder::from_default_device()?
                }
            }
        }
    } else {
        debug!("Using default device");
        DeviceSinkBuilder::from_default_device()?
    };

    let stream_handle = stream_builder.open_stream()?;
    let source = Decoder::try_from(BufReader::new(File::open(path)?))?;
    let player = Player::connect_new(stream_handle.mixer());
    player.append(source);
    player.set_volume(volume);
    wait_for_cue(&player, keep_going, CUE_POLL);

    Ok(())
}

/// Waits for `player` to finish, stopping it as soon as `keep_going` turns
/// false.
fn wait_for_cue(player: &Player, keep_going: &dyn Fn() -> bool, poll: std::time::Duration) {
    while !player.empty() {
        if !keep_going() {
            player.stop();
            return;
        }
        std::thread::sleep(poll);
    }
}

#[cfg(test)]
mod tests {
    use super::wait_for_cue;
    use rodio::buffer::SamplesBuffer;
    use rodio::Player;
    use std::num::NonZero;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    #[test]
    fn a_cue_stops_as_soon_as_its_read_is_stopped() {
        // Nothing consumes this player: the cue would never end on its own.
        let (player, _queue) = Player::new();
        player.append(SamplesBuffer::new(
            NonZero::new(1u16).unwrap(),
            NonZero::new(24_000).unwrap(),
            vec![0.0; 24_000 * 60],
        ));
        let stopped = AtomicBool::new(false);
        let started = Instant::now();
        let keep_going = || {
            if started.elapsed() > Duration::from_millis(50) {
                stopped.store(true, Ordering::SeqCst);
            }
            !stopped.load(Ordering::SeqCst)
        };
        wait_for_cue(&player, &keep_going, Duration::from_millis(5));
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
