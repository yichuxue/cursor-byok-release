//! Optional on-demand Windows UI font (`Noto Sans SC`) cache and downloader.
//!
//! Keeps the release binary free of multi-megabyte CJK font assets while
//! letting Windows users opt into a unified multi-weight Latin + CJK typeface
//! cached under `~/.cursor-byok-next/fonts/`.

use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    time::Duration,
};

use nsh_core::element::PropEnum;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

const ENHANCED_FONT_FILE: &str = "NotoSansSC[wght].ttf";
const ENHANCED_FONT_MIN_BYTES: usize = 1_000_000;
const ENHANCED_FONT_MAX_BYTES: usize = 64 * 1024 * 1024;
const ENHANCED_FONT_MAX_BYTES_U64: u64 = 64 * 1024 * 1024;
const ENHANCED_FONT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const ENHANCED_FONT_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(90);
const ENHANCED_FONT_URLS: &[&str] = &[
    "https://cdn.jsdelivr.net/gh/google/fonts@main/ofl/notosanssc/NotoSansSC%5Bwght%5D.ttf",
    "https://fastly.jsdelivr.net/gh/google/fonts@main/ofl/notosanssc/NotoSansSC%5Bwght%5D.ttf",
    "https://raw.githubusercontent.com/google/fonts/main/ofl/notosanssc/NotoSansSC%5Bwght%5D.ttf",
];

/// Which UI font family Windows uses.
///
/// Other desktop platforms ignore this preference and keep their native UI
/// fonts (`SF Pro` / `PingFang SC` on macOS, system UI font on Linux).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InterfaceFont {
    /// Refined Windows system font stack (`Segoe UI Variable` / `Segoe UI` +
    /// `Microsoft YaHei UI`) with adjusted heading weights.
    #[default]
    System,
    /// On-demand cached `Noto Sans SC` variable font for unified Latin/CJK
    /// weights (`400`/`500`/`600`/`700`) and crisp strokes.
    Enhanced,
}

/// Disk cache for the optional Windows enhanced UI font.
#[derive(Debug, Clone)]
pub struct FontCache {
    path: PathBuf,
}

impl FontCache {
    /// Resolves the managed cache path under `~/.cursor-byok-next/fonts/`.
    ///
    /// # Errors
    ///
    /// Fails when the app data directory cannot be resolved.
    pub fn managed() -> Result<Self> {
        Ok(Self::at(
            crate::storage::data_dir()?
                .join("fonts")
                .join(ENHANCED_FONT_FILE),
        ))
    }

    #[must_use]
    pub(crate) fn at(path: PathBuf) -> Self {
        Self { path }
    }

    /// Whether a non-empty cached font file exists on disk, and its byte size.
    #[must_use]
    pub fn status(&self) -> (bool, i64) {
        match fs::metadata(&self.path) {
            Ok(meta) if meta.is_file() && meta.len() > 0 => {
                (true, i64::try_from(meta.len()).unwrap_or(i64::MAX))
            }
            _ => (false, 0),
        }
    }

    /// Reads the cached font file if present and valid; deletes any corrupt or
    /// oversized cache file so the user can re-download cleanly.
    ///
    /// # Errors
    ///
    /// Fails when an existing file cannot be read from disk.
    pub fn read_valid(&self) -> Result<Option<Vec<u8>>> {
        self.read_valid_within(ENHANCED_FONT_MAX_BYTES)
    }

    fn read_valid_within(&self, max_bytes: usize) -> Result<Option<Vec<u8>>> {
        let file = match fs::File::open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(Error::Io(error)),
        };
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(Error::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cached font is not a regular file",
            )));
        }
        let size = meta.len();
        if let Some(bytes) = read_bounded(file, max_bytes, size)?
            && validate_font_bytes(&bytes, 1).is_ok()
        {
            return Ok(Some(bytes));
        }
        tracing::warn!(
            path = %self.path.display(),
            "cached interface font is invalid; removing stale file"
        );
        let _ = fs::remove_file(&self.path);
        Ok(None)
    }

    /// Returns cached font bytes when valid, or downloads from upstream mirrors
    /// and atomically persists the font to disk.
    ///
    /// # Errors
    ///
    /// Fails when every mirror fails, the downloaded payload is not a valid
    /// font, or the cache file cannot be written.
    pub async fn install(&self) -> Result<Vec<u8>> {
        self.install_from(ENHANCED_FONT_URLS, ENHANCED_FONT_MIN_BYTES)
            .await
    }

    /// Removes the cached font file if present.
    ///
    /// # Errors
    ///
    /// Fails when the existing file cannot be deleted.
    pub fn clear(&self) -> Result<()> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(Error::Io(error)),
        }
    }

    async fn install_from(&self, urls: &[&str], min_bytes: usize) -> Result<Vec<u8>> {
        if let Some(cached) = self.read_valid()? {
            return Ok(cached);
        }
        let client = font_download_client()?;
        let mut last_error = None;
        for url in urls {
            match download_font_bytes(&client, url, min_bytes).await {
                Ok(bytes) => {
                    write_validated_font(&self.path, &bytes, min_bytes)?;
                    return Ok(bytes);
                }
                Err(error) => {
                    tracing::warn!(%error, url = %url, "failed to download enhanced font mirror");
                    last_error = Some(error);
                }
            }
        }
        Err(last_error.unwrap_or_else(|| {
            Error::Storage("no mirror URLs configured for enhanced font download".into())
        }))
    }
}

fn read_bounded(reader: impl Read, max_bytes: usize, size: u64) -> io::Result<Option<Vec<u8>>> {
    let limit = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    if size > limit {
        return Ok(None);
    }
    // The file can grow after metadata(). Read at most one extra byte to detect overflow.
    let mut bytes = Vec::with_capacity(usize::try_from(size).unwrap_or(0).saturating_add(1));
    reader
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)?;
    Ok((bytes.len() <= max_bytes).then_some(bytes))
}

fn write_validated_font(path: &Path, bytes: &[u8], min_bytes: usize) -> Result<()> {
    validate_font_bytes(bytes, min_bytes)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    crate::storage::write(path, bytes)?;
    Ok(())
}

fn font_download_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .connect_timeout(ENHANCED_FONT_CONNECT_TIMEOUT)
        .timeout(ENHANCED_FONT_DOWNLOAD_TIMEOUT)
        .build()
        .map_err(Error::Http)
}

async fn download_font_bytes(
    client: &reqwest::Client,
    url: &str,
    min_bytes: usize,
) -> Result<Vec<u8>> {
    let mut response = client.get(url).send().await?;
    let status = response.status();
    if !status.is_success() {
        return Err(Error::HttpStatus {
            status: status.as_u16(),
            body: format!("font download failed for {url}"),
        });
    }
    if let Some(len) = response.content_length()
        && len > ENHANCED_FONT_MAX_BYTES_U64
    {
        return Err(Error::Storage(format!(
            "downloaded font exceeds size limit ({len} bytes)"
        )));
    }
    let capacity = response
        .content_length()
        .and_then(|len| usize::try_from(len).ok())
        .map_or(0, |len| len.min(ENHANCED_FONT_MAX_BYTES));
    let mut bytes = Vec::with_capacity(capacity);
    while let Some(chunk) = response.chunk().await? {
        if bytes.len().saturating_add(chunk.len()) > ENHANCED_FONT_MAX_BYTES {
            return Err(Error::Storage(format!(
                "downloaded font exceeds size limit ({ENHANCED_FONT_MAX_BYTES} bytes)"
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    validate_font_bytes(&bytes, min_bytes)?;
    Ok(bytes)
}

fn validate_font_bytes(bytes: &[u8], min_bytes: usize) -> Result<()> {
    if bytes.len() < min_bytes || bytes.len() > ENHANCED_FONT_MAX_BYTES {
        return Err(Error::Storage(format!(
            "font payload size {} bytes is outside valid range ({min_bytes}..={ENHANCED_FONT_MAX_BYTES})",
            bytes.len()
        )));
    }
    nsh_core::font_family(bytes).map(|_| ()).map_err(|reason| {
        Error::Storage(format!("downloaded payload is not a valid font: {reason}"))
    })
}

#[cfg(test)]
mod tests {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    use super::*;

    /// Minimal valid SFNT/TTF containing `head` and `name` tables so
    /// `nsh_core::font_family` accepts it without bundling a real font binary.
    fn minimal_ttf(family: &str) -> Vec<u8> {
        let utf16: Vec<u8> = family.encode_utf16().flat_map(u16::to_be_bytes).collect();
        let mut head = vec![0u8; 54];
        head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
        head[18..20].copy_from_slice(&1000u16.to_be_bytes());

        let mut name = Vec::new();
        name.extend_from_slice(&0u16.to_be_bytes());
        name.extend_from_slice(&1u16.to_be_bytes());
        name.extend_from_slice(&18u16.to_be_bytes());
        name.extend_from_slice(&3u16.to_be_bytes());
        name.extend_from_slice(&1u16.to_be_bytes());
        name.extend_from_slice(&0x0409u16.to_be_bytes());
        name.extend_from_slice(&1u16.to_be_bytes());
        name.extend_from_slice(&u16::try_from(utf16.len()).unwrap().to_be_bytes());
        name.extend_from_slice(&0u16.to_be_bytes());
        name.extend_from_slice(&utf16);

        let head_offset = 12usize + 32;
        let head_len = head.len();
        let name_offset = (head_offset + head_len + 3) & !3;
        let name_len = name.len();

        let mut out = Vec::with_capacity(name_offset + name_len);
        out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        out.extend_from_slice(&2u16.to_be_bytes());
        out.extend_from_slice(&32u16.to_be_bytes());
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());

        out.extend_from_slice(b"head");
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&u32::try_from(head_offset).unwrap().to_be_bytes());
        out.extend_from_slice(&u32::try_from(head_len).unwrap().to_be_bytes());

        out.extend_from_slice(b"name");
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&u32::try_from(name_offset).unwrap().to_be_bytes());
        out.extend_from_slice(&u32::try_from(name_len).unwrap().to_be_bytes());

        out.extend_from_slice(&head);
        out.resize(name_offset, 0);
        out.extend_from_slice(&name);
        out
    }

    async fn spawn_font_server(responses: Vec<(u16, Vec<u8>)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for (status, body) in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut req = [0u8; 1024];
                let _ = socket.read(&mut req).await;
                let reason = if status == 200 { "OK" } else { "Error" };
                let header = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(header.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            }
        });
        format!("http://{addr}/font.ttf")
    }

    #[test]
    fn corrupt_cached_font_is_removed_and_reported_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fonts").join("NotoSansSC[wght].ttf");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"<html>not a font</html>").unwrap();

        let cache = FontCache::at(path.clone());
        assert!(cache.status().0);
        assert_eq!(cache.read_valid().unwrap(), None);
        assert!(!path.exists());
        assert_eq!(cache.status(), (false, 0));
    }

    #[test]
    fn read_valid_enforces_cache_size_limit_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fonts").join("NotoSansSC[wght].ttf");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let ttf = minimal_ttf("Noto Sans SC");
        fs::write(&path, &ttf).unwrap();

        let cache = FontCache::at(path.clone());
        assert_eq!(
            cache.read_valid_within(ttf.len() + 1).unwrap().as_deref(),
            Some(ttf.as_slice())
        );
        assert!(path.exists());

        assert_eq!(
            cache.read_valid_within(ttf.len()).unwrap().as_deref(),
            Some(ttf.as_slice())
        );
        assert!(path.exists());

        assert_eq!(cache.read_valid_within(ttf.len() - 1).unwrap(), None);
        assert!(!path.exists());
        assert_eq!(cache.status(), (false, 0));
        assert_eq!(cache.read_valid_within(ttf.len()).unwrap(), None);
    }

    #[test]
    fn read_valid_propagates_io_error_without_removing_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fonts").join("not-a-file");
        fs::create_dir_all(&path).unwrap();

        let cache = FontCache::at(path.clone());
        let error = cache.read_valid_within(16).unwrap_err();
        assert!(
            matches!(error, Error::Io(_)),
            "expected io error, got {error}"
        );
        assert!(path.is_dir());
    }

    #[test]
    fn bounded_read_limits_a_growing_file_and_skips_an_oversized_one() {
        let mut source = io::Cursor::new(b"font-and-extra-data");
        assert_eq!(read_bounded(&mut source, 4, 5).unwrap(), None);
        assert_eq!(source.position(), 0);
        assert_eq!(read_bounded(&mut source, 4, 3).unwrap(), None);
        assert_eq!(source.position(), 5);
    }

    #[tokio::test]
    async fn install_falls_back_across_mirrors_caches_and_clears() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fonts").join("NotoSansSC[wght].ttf");
        let ttf = minimal_ttf("Noto Sans SC");

        let bad_url = spawn_font_server(vec![(503, b"unavailable".to_vec())]).await;
        let good_url = spawn_font_server(vec![(200, ttf.clone())]).await;

        let cache = FontCache::at(path.clone());
        let installed = cache
            .install_from(&[&bad_url, &good_url], 64)
            .await
            .unwrap();
        assert_eq!(installed, ttf);
        assert_eq!(cache.status(), (true, i64::try_from(ttf.len()).unwrap()));
        assert_eq!(cache.read_valid().unwrap(), Some(ttf.clone()));

        // Subsequent install hits disk cache without calling any URL.
        let cached = cache
            .install_from(&["http://127.0.0.1:1/unreachable.ttf"], 64)
            .await
            .unwrap();
        assert_eq!(cached, ttf);

        cache.clear().unwrap();
        assert_eq!(cache.status(), (false, 0));
        assert_eq!(cache.read_valid().unwrap(), None);
    }

    #[tokio::test]
    async fn install_rejects_non_font_payload_without_writing_cache() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fonts").join("NotoSansSC[wght].ttf");
        let html_url = spawn_font_server(vec![(200, vec![b'x'; 256])]).await;

        let cache = FontCache::at(path.clone());
        let err = cache.install_from(&[&html_url], 64).await.unwrap_err();
        assert!(err.to_string().contains("not a valid font"), "{err}");
        assert!(!path.exists());
    }
}
