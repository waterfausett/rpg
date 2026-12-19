//! Banner sounds on desktop: rpg-core picks the file, rodio plays it.
pub use rpg_core::sound::{collect_files, resolve_sound};
use rpg_core::sound::SoundKey;
use rpg_core::config::SoundConfig;
use std::path::Path;

/// Play the sound for `key` on a background thread at `cfg.volume`. Problems
/// (no output device, missing or undecodable file) are reported to `on_error`.
pub fn play(key: &SoundKey, cfg: &SoundConfig, sounds_dir: &Path, muted: bool, on_error: impl Fn(String) + Send + 'static) {
    if muted {
        return;
    }
    let Some(file) = resolve_sound(key, cfg, sounds_dir, &rpg_core::sound::files(sounds_dir)) else { return };
    let volume = cfg.volume.clamp(0.0, 1.0);
    // If no thread can be spawned, stay silent.
    let _ = std::thread::Builder::new().name("rpg-sound".into()).spawn(move || {
        if let Err(e) = play_file(&file, volume) {
            on_error(format!("sound {} failed: {e:#}", file.display()));
        }
    });
}

/// Play `file` once for the Settings window. Opening and decoding happen here so the
/// caller gets the error; playback itself runs on a background `rpg-sound` thread.
pub fn preview(file: &Path, volume: f32) -> anyhow::Result<()> {
    // The output stream isn't `Send`, so the thread opens the device and reports back.
    let source = rodio::Decoder::new(std::io::BufReader::new(std::fs::File::open(file)?))?;
    let volume = volume.clamp(0.0, 1.0);
    let (tx, rx) = std::sync::mpsc::channel::<anyhow::Result<()>>();
    std::thread::Builder::new().name("rpg-sound".into()).spawn(move || {
        let opened = (|| -> anyhow::Result<_> {
            let (stream, handle) = rodio::OutputStream::try_default()?;
            let sink = rodio::Sink::try_new(&handle)?;
            Ok((stream, sink))
        })();
        match opened {
            Ok((_stream, sink)) => {
                sink.set_volume(volume);
                sink.append(source);
                let _ = tx.send(Ok(()));
                sink.sleep_until_end();
            }
            Err(e) => {
                let _ = tx.send(Err(e));
            }
        }
    })?;
    rx.recv()?
}

fn play_file(file: &Path, volume: f32) -> anyhow::Result<()> {
    let (_stream, handle) = rodio::OutputStream::try_default()?;
    let sink = rodio::Sink::try_new(&handle)?;
    let source = rodio::Decoder::new(std::io::BufReader::new(std::fs::File::open(file)?))?;
    sink.set_volume(volume);
    sink.append(source);
    sink.sleep_until_end();
    Ok(())
}

