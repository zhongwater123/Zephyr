use paste_protocol::{HelperStage, PROTOCOL_VERSION};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use uuid::Uuid;

const MAGIC: &[u8; 8] = b"ZCLIPTXN";
const MAX_FILE_AGE: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Clone, Debug)]
pub struct ClipboardFormat {
    pub format_id: u32,
    pub registered_name: Option<String>,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub transaction_id: Uuid,
    pub captured_sequence: u32,
    pub phase: Option<HelperStage>,
    pub payload_sequence: Option<u32>,
    pub payload_sha256: Option<[u8; 32]>,
    pub formats: Vec<ClipboardFormat>,
}

pub fn snapshot_directory() -> Result<PathBuf, String> {
    let root = dirs::data_local_dir().ok_or_else(|| "cannot resolve LocalAppData".to_string())?;
    let directory = root.join("gy-typing").join("clipboard-transactions");
    fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    Ok(directory)
}

pub fn snapshot_path(transaction_id: Uuid) -> Result<PathBuf, String> {
    Ok(snapshot_directory()?.join(format!("{transaction_id}.ztxn")))
}

// Keep small captures inline to avoid creating a second file for short text.
// For large captures .ztxn remains a standalone capture. Later stages
// replace only a small DPAPI-protected record bound to that exact capture.
// A missing record leaves a new capture without a payload identity: recovery
// will refuse to write. Older, self-contained .ztxn files remain readable.
const STAGE_MAGIC: &[u8; 8] = b"ZCLIPSTG";
const INLINE_LIMIT: usize = 4096;

pub struct Journal {
    path: PathBuf,
    capture_digest: Option<[u8; 32]>,
    snapshot: Snapshot,
}

impl Journal {
    pub fn create(snapshot: Snapshot) -> Result<Self, String> {
        let path = snapshot_path(snapshot.transaction_id)?;
        Self::create_at(snapshot, path)
    }

    fn create_at(mut snapshot: Snapshot, path: PathBuf) -> Result<Self, String> {
        snapshot.phase = Some(HelperStage::SnapshotComplete);
        snapshot.payload_sequence = None;
        snapshot.payload_sha256 = None;
        let clear = encode(&snapshot)?;
        let capture_digest = (clear.len() > INLINE_LIMIT).then(|| encoded_digest(&clear));
        write_encrypted(&clear, &path)?;
        Ok(Self {
            path,
            capture_digest,
            snapshot,
        })
    }

    pub fn open(transaction_id: Uuid) -> Result<Self, String> {
        Self::open_at(transaction_id, snapshot_path(transaction_id)?)
    }

    fn open_at(transaction_id: Uuid, path: PathBuf) -> Result<Self, String> {
        let (mut snapshot, digest) = {
            let encrypted = fs::read(&path).map_err(|error| error.to_string())?;
            let clear = unprotect(&encrypted)?;
            drop(encrypted);
            (decode(&clear)?, encoded_digest(&clear))
        };
        if snapshot.transaction_id != transaction_id {
            return Err("snapshot transaction mismatch".into());
        }
        let capture_digest = match fs::read(path.with_extension("zstage")) {
            Ok(encrypted) => {
                let record = unprotect(&encrypted)?;
                let metadata = record
                    .strip_prefix(STAGE_MAGIC)
                    .and_then(|body| body.strip_prefix(&digest))
                    .ok_or("stage does not belong to this capture")?;
                let stage = decode(metadata)?;
                if stage.transaction_id != transaction_id
                    || stage.captured_sequence != snapshot.captured_sequence
                    || !stage.formats.is_empty()
                {
                    return Err("snapshot stage mismatch".into());
                }
                snapshot.phase = stage.phase;
                snapshot.payload_sequence = stage.payload_sequence;
                snapshot.payload_sha256 = stage.payload_sha256;
                Some(digest)
            }
            // Single-file legacy captures stay single-file during recovery.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.to_string()),
        };
        Ok(Self {
            path,
            capture_digest,
            snapshot,
        })
    }

    pub fn capture(&self) -> &Snapshot {
        &self.snapshot
    }

    pub fn published(&mut self, sequence: u32, sha256: [u8; 32]) -> Result<(), String> {
        self.snapshot.payload_sequence = Some(sequence);
        self.snapshot.payload_sha256 = Some(sha256);
        self.checkpoint(HelperStage::PayloadWritten)
    }

    pub fn checkpoint(&mut self, phase: HelperStage) -> Result<(), String> {
        let Some(digest) = self.capture_digest else {
            self.snapshot.phase = Some(phase);
            return write_encrypted(&encode(&self.snapshot)?, &self.path);
        };
        let metadata = Snapshot {
            transaction_id: self.snapshot.transaction_id,
            captured_sequence: self.snapshot.captured_sequence,
            phase: Some(phase),
            payload_sequence: self.snapshot.payload_sequence,
            payload_sha256: self.snapshot.payload_sha256,
            formats: Vec::new(),
        };
        let mut record = Vec::with_capacity(160);
        record.extend_from_slice(STAGE_MAGIC);
        record.extend_from_slice(&digest);
        record.extend_from_slice(&encode(&metadata)?);
        write_encrypted(&record, &self.path.with_extension("zstage"))?;
        self.snapshot.phase = Some(phase);
        Ok(())
    }

    pub fn remove(self) {
        if self.capture_digest.is_some() {
            let _ = fs::remove_file(self.path.with_extension("zstage"));
        }
        let _ = fs::remove_file(self.path);
    }
}

// encode appends this digest and decode verifies it before returning.
fn encoded_digest(bytes: &[u8]) -> [u8; 32] {
    bytes[bytes.len() - 32..]
        .try_into()
        .expect("fixed digest size")
}

fn write_encrypted(clear: &[u8], final_path: &Path) -> Result<(), String> {
    let encrypted = protect(clear)?;
    let temporary = final_path.with_extension("tmp");
    let mut file = File::create(&temporary).map_err(|error| error.to_string())?;
    file.write_all(&encrypted)
        .map_err(|error| error.to_string())?;
    file.sync_all().map_err(|error| error.to_string())?;
    drop(file);
    atomic_replace(&temporary, final_path)
}

pub fn cleanup_expired() -> Result<(), String> {
    let now = SystemTime::now();
    for entry in fs::read_dir(snapshot_directory()?).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let path = entry.path();
        if !is_transaction_file(&path) {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        if now.duration_since(modified).unwrap_or(MAX_FILE_AGE) >= MAX_FILE_AGE {
            let _ = fs::remove_file(path);
        }
    }
    Ok(())
}

pub fn self_check() -> Result<(), String> {
    let transaction_id = Uuid::new_v4();
    let snapshot = Snapshot {
        transaction_id,
        captured_sequence: 0,
        phase: None,
        payload_sequence: None,
        payload_sha256: None,
        formats: Vec::new(),
    };
    let journal = Journal::create(snapshot)?;
    let result = (|| {
        let restored = Journal::open(transaction_id)?;
        if restored.capture().phase != Some(HelperStage::SnapshotComplete)
            || !restored.capture().formats.is_empty()
        {
            return Err("snapshot self-check round trip mismatch".to_string());
        }
        Ok(())
    })();
    journal.remove();
    result
}

fn is_transaction_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|value| value.to_str()),
        Some("ztxn" | "zstage" | "tmp")
    ) && path
        .file_stem()
        .and_then(|value| value.to_str())
        .and_then(|value| Uuid::parse_str(value).ok())
        .is_some()
}

#[cfg(target_os = "windows")]
fn atomic_replace(source: &Path, destination: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };
    let source = source
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let destination = destination
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    unsafe {
        MoveFileExW(
            PCWSTR(source.as_ptr()),
            PCWSTR(destination.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|error| error.to_string())
}

#[cfg(not(target_os = "windows"))]
fn atomic_replace(source: &Path, destination: &Path) -> Result<(), String> {
    fs::rename(source, destination).map_err(|error| error.to_string())
}

fn encode(snapshot: &Snapshot) -> Result<Vec<u8>, String> {
    // Include the digest up front so appending it never doubles a large buffer.
    let mut capacity = 8 + 2 + 16 + 4 + 1 + 5 + 33 + 4 + 32;
    for format in &snapshot.formats {
        capacity +=
            4 + 2 + format.registered_name.as_deref().unwrap_or("").len() + 8 + format.data.len();
    }
    let mut bytes = Vec::with_capacity(capacity);
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&PROTOCOL_VERSION.to_le_bytes());
    bytes.extend_from_slice(snapshot.transaction_id.as_bytes());
    bytes.extend_from_slice(&snapshot.captured_sequence.to_le_bytes());
    bytes.push(stage_byte(snapshot.phase));
    match snapshot.payload_sequence {
        Some(value) => {
            bytes.push(1);
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        None => bytes.push(0),
    }
    match snapshot.payload_sha256 {
        Some(value) => {
            bytes.push(1);
            bytes.extend_from_slice(&value);
        }
        None => bytes.push(0),
    }
    let count = u32::try_from(snapshot.formats.len()).map_err(|_| "too many formats")?;
    bytes.extend_from_slice(&count.to_le_bytes());
    for format in &snapshot.formats {
        bytes.extend_from_slice(&format.format_id.to_le_bytes());
        let name = format.registered_name.as_deref().unwrap_or("").as_bytes();
        let name_len = u16::try_from(name.len()).map_err(|_| "format name too long")?;
        bytes.extend_from_slice(&name_len.to_le_bytes());
        bytes.extend_from_slice(name);
        let data_len = u64::try_from(format.data.len()).map_err(|_| "format data too long")?;
        bytes.extend_from_slice(&data_len.to_le_bytes());
        bytes.extend_from_slice(&format.data);
    }
    let digest = Sha256::digest(&bytes);
    bytes.extend_from_slice(&digest);
    Ok(bytes)
}

fn decode(bytes: &[u8]) -> Result<Snapshot, String> {
    if bytes.len() < MAGIC.len() + 2 + 16 + 4 + 1 + 1 + 1 + 4 + 32 {
        return Err("snapshot is truncated".to_string());
    }
    let (body, expected_digest) = bytes.split_at(bytes.len() - 32);
    if Sha256::digest(body).as_slice() != expected_digest {
        return Err("snapshot integrity mismatch".to_string());
    }
    let mut cursor = Cursor::new(body);
    let mut magic = [0u8; 8];
    cursor
        .read_exact(&mut magic)
        .map_err(|error| error.to_string())?;
    if &magic != MAGIC {
        return Err("snapshot magic mismatch".to_string());
    }
    let version = read_u16(&mut cursor)?;
    if version != PROTOCOL_VERSION {
        return Err("snapshot protocol mismatch".to_string());
    }
    let mut uuid = [0u8; 16];
    cursor
        .read_exact(&mut uuid)
        .map_err(|error| error.to_string())?;
    let transaction_id = Uuid::from_bytes(uuid);
    let captured_sequence = read_u32(&mut cursor)?;
    let phase = byte_stage(read_u8(&mut cursor)?)?;
    let payload_sequence = if read_u8(&mut cursor)? == 1 {
        Some(read_u32(&mut cursor)?)
    } else {
        None
    };
    let payload_sha256 = if read_u8(&mut cursor)? == 1 {
        let mut digest = [0u8; 32];
        cursor
            .read_exact(&mut digest)
            .map_err(|error| error.to_string())?;
        Some(digest)
    } else {
        None
    };
    let count = read_u32(&mut cursor)? as usize;
    if count > 256 {
        return Err("snapshot format count exceeds limit".to_string());
    }
    let mut formats = Vec::with_capacity(count);
    let mut total = 0usize;
    for _ in 0..count {
        let format_id = read_u32(&mut cursor)?;
        let name_len = read_u16(&mut cursor)? as usize;
        let mut name = vec![0u8; name_len];
        cursor
            .read_exact(&mut name)
            .map_err(|error| error.to_string())?;
        let data_len = usize::try_from(read_u64(&mut cursor)?).map_err(|_| "format too large")?;
        total = total
            .checked_add(data_len)
            .ok_or("snapshot size overflow")?;
        if data_len > 64 * 1024 * 1024 || total > 128 * 1024 * 1024 {
            return Err("snapshot size exceeds limit".to_string());
        }
        let mut data = vec![0u8; data_len];
        cursor
            .read_exact(&mut data)
            .map_err(|error| error.to_string())?;
        formats.push(ClipboardFormat {
            format_id,
            registered_name: if name.is_empty() {
                None
            } else {
                Some(String::from_utf8(name).map_err(|_| "invalid format name")?)
            },
            data,
        });
    }
    if cursor.position() != body.len() as u64 {
        return Err("snapshot has trailing data".to_string());
    }
    Ok(Snapshot {
        transaction_id,
        captured_sequence,
        phase,
        payload_sequence,
        payload_sha256,
        formats,
    })
}

fn stage_byte(stage: Option<HelperStage>) -> u8 {
    match stage {
        None => 0,
        Some(HelperStage::SnapshotComplete) => 1,
        Some(HelperStage::PayloadWriteStarted) => 2,
        Some(HelperStage::PayloadWritten) => 3,
        Some(HelperStage::TargetVerified) => 4,
        Some(HelperStage::PasteSubmitting) => 5,
        Some(HelperStage::PasteSubmitted) => 6,
        Some(HelperStage::RestoreStarted) => 7,
    }
}

fn byte_stage(value: u8) -> Result<Option<HelperStage>, String> {
    Ok(match value {
        0 => None,
        1 => Some(HelperStage::SnapshotComplete),
        2 => Some(HelperStage::PayloadWriteStarted),
        3 => Some(HelperStage::PayloadWritten),
        4 => Some(HelperStage::TargetVerified),
        5 => Some(HelperStage::PasteSubmitting),
        6 => Some(HelperStage::PasteSubmitted),
        7 => Some(HelperStage::RestoreStarted),
        _ => return Err("invalid snapshot stage".to_string()),
    })
}

fn read_u8(cursor: &mut Cursor<&[u8]>) -> Result<u8, String> {
    let mut bytes = [0u8; 1];
    cursor
        .read_exact(&mut bytes)
        .map_err(|error| error.to_string())?;
    Ok(bytes[0])
}

fn read_u16(cursor: &mut Cursor<&[u8]>) -> Result<u16, String> {
    let mut bytes = [0u8; 2];
    cursor
        .read_exact(&mut bytes)
        .map_err(|error| error.to_string())?;
    Ok(u16::from_le_bytes(bytes))
}

fn read_u32(cursor: &mut Cursor<&[u8]>) -> Result<u32, String> {
    let mut bytes = [0u8; 4];
    cursor
        .read_exact(&mut bytes)
        .map_err(|error| error.to_string())?;
    Ok(u32::from_le_bytes(bytes))
}

fn read_u64(cursor: &mut Cursor<&[u8]>) -> Result<u64, String> {
    let mut bytes = [0u8; 8];
    cursor
        .read_exact(&mut bytes)
        .map_err(|error| error.to_string())?;
    Ok(u64::from_le_bytes(bytes))
}

// Keep the DPAPI allocation alive for the file write or decode instead of
// copying a second full-size buffer into a Vec.
#[cfg(target_os = "windows")]
struct DpapiBytes(windows::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB);

#[cfg(target_os = "windows")]
impl std::ops::Deref for DpapiBytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        if self.0.cbData == 0 {
            return &[];
        }
        // SAFETY: only successful DPAPI calls construct this owner. Their
        // output is valid for cbData bytes and freed only on drop.
        unsafe { std::slice::from_raw_parts(self.0.pbData, self.0.cbData as usize) }
    }
}

#[cfg(target_os = "windows")]
impl Drop for DpapiBytes {
    fn drop(&mut self) {
        use windows::Win32::Foundation::{LocalFree, HLOCAL};
        unsafe { LocalFree(HLOCAL(self.0.pbData.cast())) };
    }
}

#[cfg(target_os = "windows")]
fn protect(clear: &[u8]) -> Result<DpapiBytes, String> {
    use windows::Win32::Security::Cryptography::{CryptProtectData, CRYPT_INTEGER_BLOB};
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(clear.len()).map_err(|_| "snapshot too large")?,
        pbData: clear.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe { CryptProtectData(&input, None, None, None, None, 0, &mut output) }
        .map_err(|error| error.to_string())?;
    Ok(DpapiBytes(output))
}

#[cfg(target_os = "windows")]
fn unprotect(encrypted: &[u8]) -> Result<DpapiBytes, String> {
    use windows::Win32::Security::Cryptography::{CryptUnprotectData, CRYPT_INTEGER_BLOB};
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(encrypted.len()).map_err(|_| "snapshot too large")?,
        pbData: encrypted.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe { CryptUnprotectData(&input, None, None, None, None, 0, &mut output) }
        .map_err(|error| error.to_string())?;
    Ok(DpapiBytes(output))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Uses generated bytes in new temporary files, never the system clipboard.
    #[test]
    #[ignore = "local Windows DPAPI and disk latency measurement"]
    fn measure_snapshot_stages() {
        use std::time::Instant;
        for size in [512, 256 * 1024, 4 * 1024 * 1024, 16 * 1024 * 1024] {
            let mut before_submit = Vec::new();
            let mut total = Vec::new();
            for _ in 0..11 {
                let transaction_id = Uuid::new_v4();
                let path = std::env::temp_dir().join(format!("gy-typing-{transaction_id}.ztxn"));
                let snapshot = Snapshot {
                    transaction_id,
                    captured_sequence: 21,
                    phase: Some(HelperStage::SnapshotComplete),
                    payload_sequence: None,
                    payload_sha256: None,
                    formats: vec![ClipboardFormat {
                        format_id: 0xc001,
                        registered_name: Some("synthetic".into()),
                        data: vec![7; size],
                    }],
                };
                let start = Instant::now();
                let mut journal = Journal::create_at(snapshot, path.clone()).unwrap();
                journal
                    .checkpoint(HelperStage::PayloadWriteStarted)
                    .unwrap();
                journal.published(22, [9; 32]).unwrap();
                before_submit.push(start.elapsed().as_micros());
                journal.checkpoint(HelperStage::PasteSubmitted).unwrap();
                journal.checkpoint(HelperStage::RestoreStarted).unwrap();
                total.push(start.elapsed().as_micros());
                let restored = Journal::open_at(transaction_id, path.clone())
                    .unwrap()
                    .snapshot;
                assert_eq!(restored.phase, journal.capture().phase);
                assert_eq!(restored.formats[0].data, journal.capture().formats[0].data);
                journal.remove();
            }
            before_submit.sort_unstable();
            total.sort_unstable();
            eprintln!(
                "bytes={size} before_submit_us={} all_stages_us={}",
                before_submit[5], total[5]
            );
        }
    }

    #[test]
    fn snapshot_binary_round_trips_and_detects_tampering() {
        let snapshot = Snapshot {
            transaction_id: Uuid::nil(),
            captured_sequence: 12,
            phase: Some(HelperStage::PayloadWritten),
            payload_sequence: Some(15),
            payload_sha256: Some([7; 32]),
            formats: vec![ClipboardFormat {
                format_id: 13,
                registered_name: None,
                data: vec![65, 0, 0, 0],
            }],
        };
        let encoded = encode(&snapshot).unwrap();
        let decoded = decode(&encoded).unwrap();
        assert_eq!(decoded.transaction_id, snapshot.transaction_id);
        assert_eq!(decoded.formats[0].data, snapshot.formats[0].data);
        let mut tampered = encoded;
        tampered[10] ^= 1;
        assert!(decode(&tampered).is_err());
    }

    #[test]
    fn encrypted_snapshot_can_be_atomically_replaced_across_stages() {
        let (snapshot, path) = fixture();
        let transaction_id = snapshot.transaction_id;
        let mut journal = Journal::create_at(snapshot, path.clone()).unwrap();
        let capture_bytes = fs::read(&path).unwrap();
        let stage_path = path.with_extension("zstage");
        let reopen = || {
            Journal::open_at(transaction_id, path.clone())
                .unwrap()
                .snapshot
        };
        assert_eq!(reopen().phase, Some(HelperStage::SnapshotComplete));
        journal
            .checkpoint(HelperStage::PayloadWriteStarted)
            .unwrap();
        assert_eq!(reopen().payload_sequence, None);
        journal.published(22, [9; 32]).unwrap();
        for phase in [
            HelperStage::PayloadWritten,
            HelperStage::PasteSubmitted,
            HelperStage::RestoreStarted,
        ] {
            if phase != HelperStage::PayloadWritten {
                journal.checkpoint(phase).unwrap();
            }
            let restored = reopen();
            assert_eq!(restored.phase, Some(phase));
            assert_eq!(restored.payload_sequence, Some(22));
            assert_eq!(restored.payload_sha256, Some([9; 32]));
            assert_eq!(restored.formats[0].data, journal.capture().formats[0].data);
            assert_eq!(fs::read(&path).unwrap(), capture_bytes);
        }
        assert!(stage_path.exists());
        journal.remove();
        assert!(!stage_path.exists());
        assert!(!path.exists());
    }

    fn fixture() -> (Snapshot, PathBuf) {
        let transaction_id = Uuid::new_v4();
        let path = std::env::temp_dir().join(format!("gy-typing-{transaction_id}.ztxn"));
        let snapshot = Snapshot {
            transaction_id,
            captured_sequence: 123,
            phase: None,
            payload_sequence: None,
            payload_sha256: None,
            formats: vec![ClipboardFormat {
                format_id: 0xc001,
                registered_name: Some("fixture".into()),
                data: vec![5; 8192],
            }],
        };
        (snapshot, path)
    }

    #[test]
    fn small_captures_keep_the_single_file_round_trip() {
        let (mut snapshot, path) = fixture();
        snapshot.formats[0].data.truncate(512);
        let id = snapshot.transaction_id;
        let mut journal = Journal::create_at(snapshot, path.clone()).unwrap();
        journal
            .checkpoint(HelperStage::PayloadWriteStarted)
            .unwrap();
        journal.published(22, [9; 32]).unwrap();
        assert!(!path.with_extension("zstage").exists());
        let recovered = Journal::open_at(id, path).unwrap();
        assert_eq!(recovered.capture().payload_sequence, Some(22));
        assert_eq!(recovered.capture().payload_sha256, Some([9; 32]));
        assert_eq!(recovered.capture().formats[0].data, vec![5; 512]);
        journal.remove();
    }

    #[test]
    fn damaged_or_missing_stage_cannot_authorize_restoration() {
        let (snapshot, path) = fixture();
        let id = snapshot.transaction_id;
        let mut journal = Journal::create_at(snapshot, path.clone()).unwrap();
        journal.published(456, [7; 32]).unwrap();
        let stage_path = path.with_extension("zstage");
        assert!(fs::metadata(&stage_path).unwrap().len() < 4096);
        assert!(Journal::open_at(Uuid::new_v4(), path.clone()).is_err());
        fs::write(&stage_path, b"truncated").unwrap();
        assert!(Journal::open_at(id, path.clone()).is_err());
        fs::remove_file(stage_path).unwrap();
        let recovered = Journal::open_at(id, path).unwrap();
        assert_eq!(recovered.capture().payload_sequence, None);
        assert_eq!(recovered.capture().payload_sha256, None);
        journal.remove();
    }

    #[test]
    fn stage_rejects_even_a_same_id_capture_with_different_bytes() {
        let (mut snapshot, path) = fixture();
        let id = snapshot.transaction_id;
        let mut journal = Journal::create_at(snapshot.clone(), path.clone()).unwrap();
        journal.published(456, [7; 32]).unwrap();
        snapshot.formats[0].data[0] ^= 1;
        snapshot.phase = Some(HelperStage::SnapshotComplete);
        write_encrypted(&encode(&snapshot).unwrap(), &path).unwrap();
        assert!(Journal::open_at(id, path).is_err());
        journal.remove();
    }

    #[test]
    fn standalone_legacy_snapshot_retains_its_payload_identity() {
        let (mut snapshot, path) = fixture();
        snapshot.phase = Some(HelperStage::PayloadWritten);
        snapshot.payload_sequence = Some(456);
        snapshot.payload_sha256 = Some([7; 32]);
        write_encrypted(&encode(&snapshot).unwrap(), &path).unwrap();
        let mut journal = Journal::open_at(snapshot.transaction_id, path.clone()).unwrap();
        assert_eq!(journal.capture().payload_sequence, Some(456));
        journal.checkpoint(HelperStage::RestoreStarted).unwrap();
        let reopened = Journal::open_at(snapshot.transaction_id, path).unwrap();
        assert_eq!(reopened.capture().phase, Some(HelperStage::RestoreStarted));
        assert_eq!(reopened.capture().payload_sha256, Some([7; 32]));
        journal.remove();
    }

    #[test]
    fn stage_cleanup_only_recognizes_transaction_filenames() {
        let name = format!("{}.zstage", Uuid::new_v4());
        assert!(is_transaction_file(Path::new(&name)));
        assert!(!is_transaction_file(Path::new("other.zstage")));
        assert!(!is_transaction_file(
            &Path::new(&name).with_extension("txt")
        ));
    }
}
