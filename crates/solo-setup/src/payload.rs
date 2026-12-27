//! The files to install travel at the end of this program:
//! the program, a compressed tar, then a footer that says where the tar begins.
//! Without them the same program is the uninstaller.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Take, Write};
use std::path::Path;

use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};

const MARK: &[u8; 16] = b"SOLO PAYLOAD v1\n";
/// Compressed size, unpacked size, SHA-256 of the compressed part, mark.
const FOOTER: u64 = 8 + 8 + 32 + 16;

pub struct Payload {
    file: File,
    program: u64,
    packed: u64,
    unpacked: u64,
    hash: [u8; 32],
}

impl Payload {
    /// `None` when this program carries nothing.
    pub fn open(path: &Path) -> Result<Option<Self>> {
        let mut file = File::open(path)?;
        let size = file.metadata()?.len();
        if size < FOOTER {
            return Ok(None);
        }
        file.seek(SeekFrom::End(-(FOOTER as i64)))?;
        let mut footer = [0; FOOTER as usize];
        file.read_exact(&mut footer)?;
        if &footer[48..] != MARK {
            return Ok(None);
        }
        let number = |at: usize| u64::from_le_bytes(footer[at..at + 8].try_into().unwrap());
        let (packed, unpacked) = (number(0), number(8));
        let program =
            size.checked_sub(FOOTER).and_then(|s| s.checked_sub(packed)).context("The installer is damaged")?;
        Ok(Some(Self { file, program, packed, unpacked, hash: footer[16..48].try_into().unwrap() }))
    }

    /// Writes this program without its payload, which makes it the uninstaller.
    pub fn write_program(&mut self, to: &Path) -> Result<()> {
        self.file.seek(SeekFrom::Start(0))?;
        std::io::copy(&mut (&mut self.file).take(self.program), &mut File::create(to)?)?;
        Ok(())
    }

    /// Unpacks into `folder`. Each file replaces its older version only once it is complete.
    pub fn unpack(&mut self, folder: &Path, mut progress: impl FnMut(f32)) -> Result<()> {
        self.file.seek(SeekFrom::Start(self.program))?;
        let mut hash = Sha256::new();
        std::io::copy(&mut (&mut self.file).take(self.packed), &mut hash)?;
        ensure!(hash.finalize()[..] == self.hash, "The installer is damaged");
        self.file.seek(SeekFrom::Start(self.program))?;
        let packed: Take<&mut File> = (&mut self.file).take(self.packed);
        let reader = ruzstd::decoding::StreamingDecoder::new(packed).context("The installer is damaged")?;
        let mut archive = tar::Archive::new(reader);
        let (mut done, mut buf) = (0u64, vec![0; 256 * 1024]);
        for entry in archive.entries()? {
            let mut entry = entry.context("The installer is damaged")?;
            let path = entry.path()?.into_owned();
            let name = path.file_name().context("The installer is damaged")?;
            ensure!(path.as_os_str() == name, "The installer is damaged");
            let (target, fresh) = (folder.join(name), folder.join(format!("{}.new", name.to_string_lossy())));
            let mut file = File::create(&fresh)?;
            loop {
                let n = entry.read(&mut buf).context("The installer is damaged")?;
                if n == 0 {
                    break;
                }
                file.write_all(&buf[..n])?;
                done += n as u64;
                progress(done as f32 / self.unpacked.max(1) as f32);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(fs::Permissions::from_mode(entry.header().mode()? & 0o755))?;
            }
            drop(file);
            fs::rename(&fresh, &target).with_context(|| format!("Cannot replace {}", target.display()))?;
        }
        Ok(())
    }
}

/// Does the same as `scripts/make-setup.py`.
#[cfg(test)]
fn attach(program: &Path, packed: &Path, unpacked: u64, out: &Path) -> Result<()> {
    let (program, packed) = (fs::read(program)?, fs::read(packed)?);
    let mut file = File::create(out)?;
    file.write_all(&program)?;
    file.write_all(&packed)?;
    file.write_all(&(packed.len() as u64).to_le_bytes())?;
    file.write_all(&unpacked.to_le_bytes())?;
    file.write_all(&Sha256::digest(&packed))?;
    file.write_all(MARK)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tar_with(name: &str, data: &[u8]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o755);
        // Written by hand, since the library refuses unsafe names.
        header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_cksum();
        builder.append(&header, data).unwrap();
        builder.into_inner().unwrap()
    }

    fn installer(folder: &Path, tar: &[u8]) -> std::path::PathBuf {
        use ruzstd::encoding::{compress_to_vec, CompressionLevel};
        let [program, packed, out] = ["program", "packed", "setup"].map(|n| folder.join(n));
        fs::write(&program, b"the program itself").unwrap();
        fs::write(&packed, compress_to_vec(tar, CompressionLevel::Fastest)).unwrap();
        attach(&program, &packed, tar.len() as u64, &out).unwrap();
        out
    }

    fn folder(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("solo-payload-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("to")).unwrap();
        dir
    }

    #[test]
    fn unpacks_what_was_attached() {
        let dir = folder("good");
        let data = vec![7u8; 700_000];
        let mut payload = Payload::open(&installer(&dir, &tar_with("solo", &data))).unwrap().unwrap();
        fs::write(dir.join("to/solo"), b"old version").unwrap();
        let mut last = 0.0;
        payload.unpack(&dir.join("to"), |p| last = p).unwrap();
        assert_eq!(fs::read(dir.join("to/solo")).unwrap(), data);
        assert!(last > 0.9, "{last}");
        payload.write_program(&dir.join("bare")).unwrap();
        assert_eq!(fs::read(dir.join("bare")).unwrap(), b"the program itself");
        assert!(Payload::open(&dir.join("bare")).unwrap().is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn refuses_damage_and_keeps_the_old_version() {
        let dir = folder("bad");
        let out = installer(&dir, &tar_with("solo", &(0..300_000).map(|i| (i * i / 7) as u8).collect::<Vec<_>>()));
        let mut bytes = fs::read(&out).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle..middle + 400].fill(0xAA);
        fs::write(&out, bytes).unwrap();
        fs::write(dir.join("to/solo"), b"old version").unwrap();
        assert!(Payload::open(&out).unwrap().unwrap().unpack(&dir.join("to"), |_| {}).is_err());
        assert_eq!(fs::read(dir.join("to/solo")).unwrap(), b"old version");
        // Nothing may land outside the folder.
        let out = installer(&dir, &tar_with("../evil", b"x"));
        assert!(Payload::open(&out).unwrap().unwrap().unpack(&dir.join("to"), |_| {}).is_err());
        assert!(!dir.join("evil").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
