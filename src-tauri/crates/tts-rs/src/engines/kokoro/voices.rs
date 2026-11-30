use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use super::model::KokoroError;

/// Storage for all loaded voice style vectors.
///
/// Each voice is stored as a flat list of style vectors, where each vector
/// has 256 floats. The index into the list corresponds to the phoneme token
/// count, enabling prosody-consistent synthesis.
pub struct VoiceStore {
    voices: HashMap<String, Vec<[f32; 256]>>,
    /// The voices `list_voices` offers, when not all of them: a model with
    /// its own raw voices only borrows the archive's styles.
    listed: Option<Vec<String>>,
}

/// Name of the Kokoro voice archive inside a model directory.
pub const VOICE_ARCHIVE: &str = "voices-v1.0.bin";

/// Extension of a raw voice file: float32 little-endian rows of 256.
pub const RAW_VOICE_EXT: &str = "voice";

impl VoiceStore {
    /// Load all voices from a .npz (numpy zip) file.
    ///
    /// The file should be a standard .npz archive where each entry is a
    /// .npy file named after the voice (e.g., `af_heart.npy`).
    pub fn load(path: &Path) -> Result<Self, KokoroError> {
        let file = File::open(path)?;
        let mut zip = zip::ZipArchive::new(file)
            .map_err(|e| KokoroError::VoiceParse(format!("Failed to open zip archive: {e}")))?;

        let mut voices = HashMap::new();

        for i in 0..zip.len() {
            let mut entry = zip.by_index(i).map_err(|e| {
                KokoroError::VoiceParse(format!("Failed to read zip entry {i}: {e}"))
            })?;

            let raw_name = entry.name().to_string();
            // Voice name is the entry name without the .npy extension
            let voice_name = raw_name
                .trim_end_matches('/')
                .trim_end_matches(".npy")
                .to_string();

            if voice_name.is_empty() || raw_name.ends_with('/') {
                continue;
            }

            let mut data = Vec::new();
            entry
                .read_to_end(&mut data)
                .map_err(|e| KokoroError::VoiceParse(format!("Failed to read {raw_name}: {e}")))?;

            let style_vectors = parse_npy(&data, &raw_name)?;
            voices.insert(voice_name, style_vectors);
        }

        log::info!("Loaded {} voices", voices.len());
        Ok(Self {
            voices,
            listed: None,
        })
    }

    /// Load only the Kokoro archive (`voices-v1.0.bin`) of a model directory,
    /// as the app always ran Kokoro-82M.
    pub fn load_archive_dir(model_dir: &Path) -> Result<Self, KokoroError> {
        let archive = model_dir.join(VOICE_ARCHIVE);
        if !archive.exists() {
            return Err(KokoroError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!(
                    "Voice file not found at {}. Download it from the Kokoro model repository.",
                    archive.display()
                ),
            )));
        }
        Self::load(&archive)
    }

    /// Load the voices of a model directory: the Kokoro archive
    /// (`voices-v1.0.bin`) and every raw `<voice>.voice` file. With raw
    /// voices present, they are the model's own voices for their language:
    /// the archive's voices of that language are left out of the list, and
    /// its voices of the other languages are listed after them.
    pub fn load_dir(model_dir: &Path) -> Result<Self, KokoroError> {
        let archive = model_dir.join(VOICE_ARCHIVE);
        let mut store = if archive.exists() {
            Self::load(&archive)?
        } else {
            Self {
                voices: HashMap::new(),
                listed: None,
            }
        };
        let mut raw = Vec::new();
        for entry in std::fs::read_dir(model_dir)? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some(RAW_VOICE_EXT) {
                continue;
            }
            let Some(name) = path.file_stem().and_then(|n| n.to_str()) else {
                continue;
            };
            let data = std::fs::read(&path)?;
            let styles = parse_raw(&data, name)?;
            store.voices.insert(name.to_string(), styles);
            raw.push(name.to_string());
        }
        if store.voices.is_empty() {
            return Err(KokoroError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!(
                    "No voices in {}: expected {VOICE_ARCHIVE} or *.{RAW_VOICE_EXT} files",
                    model_dir.display()
                ),
            )));
        }
        if !raw.is_empty() {
            raw.sort_unstable();
            // The first letter of a voice name is its language.
            let own: Vec<Option<char>> = raw.iter().map(|v| v.chars().next()).collect();
            let mut others: Vec<String> = store
                .voices
                .keys()
                .filter(|v| !raw.contains(v) && !own.contains(&v.chars().next()))
                .cloned()
                .collect();
            others.sort_unstable();
            raw.extend(others);
            store.listed = Some(raw);
        }
        Ok(store)
    }

    /// Get the style vector for a voice at the given index.
    ///
    /// The index is clamped to the valid range, so any index is safe.
    pub fn get_style(&self, voice: &str, idx: usize) -> Result<[f32; 256], KokoroError> {
        let styles = self
            .voices
            .get(voice)
            .ok_or_else(|| KokoroError::VoiceNotFound(voice.to_string()))?;

        let clamped = idx.min(styles.len().saturating_sub(1));
        Ok(styles[clamped])
    }

    /// Whether a style named `voice` is loaded, listed or not.
    pub fn contains(&self, voice: &str) -> bool {
        self.voices.contains_key(voice)
    }

    /// List all available voice names in sorted order.
    pub fn list_voices(&self) -> Vec<&str> {
        if let Some(listed) = &self.listed {
            return listed.iter().map(String::as_str).collect();
        }
        let mut names: Vec<&str> = self.voices.keys().map(|s| s.as_str()).collect();
        names.sort_unstable();
        names
    }
}

/// Parse a raw voice: float32 little-endian rows of 256, at least one.
fn parse_raw(data: &[u8], name: &str) -> Result<Vec<[f32; 256]>, KokoroError> {
    const ROW: usize = 256 * 4;
    if data.is_empty() || !data.len().is_multiple_of(ROW) {
        return Err(KokoroError::VoiceParse(format!(
            "{name}: {} bytes is not a whole number of 256-float rows",
            data.len()
        )));
    }
    let floats: Vec<f32> = (0..data.len() / 4)
        .map(|k| {
            f32::from_le_bytes([
                data[4 * k],
                data[4 * k + 1],
                data[4 * k + 2],
                data[4 * k + 3],
            ])
        })
        .collect();
    Ok((0..floats.len() / 256)
        .map(|row| {
            let mut vec = [0f32; 256];
            vec.copy_from_slice(&floats[row * 256..(row + 1) * 256]);
            vec
        })
        .collect())
}

/// Parse a numpy .npy file into a list of style vectors.
///
/// Expects a 2D float32 array of shape `[N, 256]` in little-endian format.
fn parse_npy(data: &[u8], name: &str) -> Result<Vec<[f32; 256]>, KokoroError> {
    // Verify numpy magic bytes: \x93NUMPY
    if data.len() < 10 {
        return Err(KokoroError::VoiceParse(format!(
            "{name}: file too short ({} bytes)",
            data.len()
        )));
    }

    if &data[0..6] != b"\x93NUMPY" {
        return Err(KokoroError::VoiceParse(format!(
            "{name}: invalid numpy magic bytes"
        )));
    }

    // major version at [6], minor at [7], header_len at [8..10] (little-endian u16)
    let header_len = u16::from_le_bytes([data[8], data[9]]) as usize;
    let data_offset = 10 + header_len;

    if data.len() < data_offset {
        return Err(KokoroError::VoiceParse(format!(
            "{name}: header truncated (need {data_offset} bytes, got {})",
            data.len()
        )));
    }

    let float_data = &data[data_offset..];
    if !float_data.len().is_multiple_of(4) {
        return Err(KokoroError::VoiceParse(format!(
            "{name}: float data length {} is not a multiple of 4",
            float_data.len()
        )));
    }

    let n_floats = float_data.len() / 4;
    if !n_floats.is_multiple_of(256) {
        return Err(KokoroError::VoiceParse(format!(
            "{name}: float count {n_floats} is not a multiple of 256 (style vector dim)"
        )));
    }

    let n_styles = n_floats / 256;
    if n_styles == 0 {
        return Err(KokoroError::VoiceParse(format!("{name}: no style rows")));
    }
    let mut result = Vec::with_capacity(n_styles);

    for i in 0..n_styles {
        let mut vec = [0f32; 256];
        for (j, slot) in vec.iter_mut().enumerate() {
            let offset = (i * 256 + j) * 4;
            *slot = f32::from_le_bytes([
                float_data[offset],
                float_data[offset + 1],
                float_data[offset + 2],
                float_data[offset + 3],
            ]);
        }
        result.push(vec);
    }

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::VoiceStore;

    fn raw_voice(rows: usize, fill: f32) -> Vec<u8> {
        (0..rows * 256).flat_map(|_| fill.to_le_bytes()).collect()
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("tts-rs-voices-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Canora ships each voice as raw float32 rows ([510, 256]); the app
    /// stores them as `<voice>.voice` next to the model.
    #[test]
    fn loads_raw_voices_from_a_model_directory() {
        let dir = temp_dir("raw");
        std::fs::write(dir.join("pf_beatriz.voice"), raw_voice(510, 0.5)).unwrap();
        std::fs::write(dir.join("pm_rafael.voice"), raw_voice(510, -0.25)).unwrap();
        let store = VoiceStore::load_dir(&dir).unwrap();
        assert_eq!(store.list_voices(), vec!["pf_beatriz", "pm_rafael"]);
        assert_eq!(store.get_style("pf_beatriz", 3).unwrap()[0], 0.5);
        assert_eq!(store.get_style("pm_rafael", 9999).unwrap()[255], -0.25);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Next to raw voices, the Kokoro archive lends its voices of the other
    /// languages (the English voice of a second language): the raw voices
    /// replace the archive's voices of their own language.
    #[test]
    fn raw_voices_replace_the_archive_voices_of_their_language() {
        let dir = temp_dir("mixed");
        std::fs::write(dir.join("pf_beatriz.voice"), raw_voice(510, 0.5)).unwrap();
        write_npz(
            &dir.join("voices-v1.0.bin"),
            &[("af_heart", 0.75), ("pf_dora", 0.1)],
        );
        let store = VoiceStore::load_dir(&dir).unwrap();
        assert_eq!(store.list_voices(), vec!["pf_beatriz", "af_heart"]);
        assert!(store.contains("pf_dora"));
        assert_eq!(store.get_style("af_heart", 0).unwrap()[0], 0.75);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_archive_alone_lists_its_voices() {
        let dir = temp_dir("npz");
        write_npz(
            &dir.join("voices-v1.0.bin"),
            &[("af_heart", 0.75), ("pf_dora", 0.1)],
        );
        let store = VoiceStore::load_dir(&dir).unwrap();
        assert_eq!(store.list_voices(), vec!["af_heart", "pf_dora"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_raw_voice_of_the_wrong_size_is_refused() {
        let dir = temp_dir("bad");
        std::fs::write(dir.join("pf_beatriz.voice"), vec![0u8; 1000]).unwrap();
        assert!(VoiceStore::load_dir(&dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Kokoro-82M as the app always ran it reads only its archive: a stray
    /// `.voice` file neither breaks nor changes it.
    #[test]
    fn the_archive_alone_ignores_raw_voice_files() {
        let dir = temp_dir("archive-only");
        write_npz(&dir.join("voices-v1.0.bin"), &[("af_heart", 0.75)]);
        std::fs::write(dir.join("af_heart.voice"), vec![0u8; 10]).unwrap();
        let store = VoiceStore::load_archive_dir(&dir).unwrap();
        assert_eq!(store.list_voices(), vec!["af_heart"]);
        assert_eq!(store.get_style("af_heart", 0).unwrap()[0], 0.75);
        let empty = temp_dir("archive-missing");
        assert!(VoiceStore::load_archive_dir(&empty).is_err());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&empty);
    }

    /// A voice without a single style row is refused when loading, so
    /// `contains` never offers one that `get_style` cannot serve.
    #[test]
    fn a_voice_without_rows_is_refused() {
        let dir = temp_dir("zero");
        write_npz(&dir.join("voices-v1.0.bin"), &[("af_heart", 0.75)]);
        let file = std::fs::File::create(dir.join("empty.bin")).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file::<_, ()>("af_empty.npy", zip::write::SimpleFileOptions::default())
            .unwrap();
        let header = b"{'descr': '<f4', 'fortran_order': False, 'shape': (0, 1, 256), }";
        let mut npy = b"\x93NUMPY\x01\x00".to_vec();
        npy.extend_from_slice(&(header.len() as u16).to_le_bytes());
        npy.extend_from_slice(header);
        std::io::Write::write_all(&mut zip, &npy).unwrap();
        zip.finish().unwrap();
        assert!(VoiceStore::load(&dir.join("empty.bin")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_directory_without_voices_is_refused() {
        let dir = temp_dir("none");
        assert!(VoiceStore::load_dir(&dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn write_npz(path: &std::path::Path, voices: &[(&str, f32)]) {
        use std::io::Write;
        let file = std::fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        for (name, fill) in voices {
            zip.start_file::<_, ()>(
                format!("{name}.npy"),
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            let header = b"{'descr': '<f4', 'fortran_order': False, 'shape': (2, 1, 256), }";
            let mut npy = b"\x93NUMPY\x01\x00".to_vec();
            npy.extend_from_slice(&(header.len() as u16).to_le_bytes());
            npy.extend_from_slice(header);
            npy.extend(raw_voice(2, *fill));
            zip.write_all(&npy).unwrap();
        }
        zip.finish().unwrap();
    }
}
