use crate::error::{BridgeError, Result};
use samloader_fus::{FusClient, PartSink, TransferConfig, TransferStart, transfer_resumable};
use std::path::{Path, PathBuf};
use std::io;
use tokio::fs::{File, OpenOptions};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

struct FileSink {
    ckpt_path: PathBuf,
    file: Option<File>,
}

impl FileSink {
    async fn new(file_path: impl AsRef<Path>) -> io::Result<Self> {
        let file_path = file_path.as_ref().to_path_buf();
        let ckpt_path = PathBuf::from(format!("{}.ckpt", file_path.display()));
        if let Some(parent) = file_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(&file_path)
            .await?;
        Ok(Self {
            ckpt_path,
            file: Some(file),
        })
    }
}

impl PartSink for FileSink {
    async fn existing_len(&mut self) -> io::Result<u64> {
        if let Some(f) = &mut self.file {
            Ok(f.metadata().await?.len())
        } else {
            Ok(0)
        }
    }

    async fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let f = self.file.as_mut().ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "file closed"))?;
        f.seek(std::io::SeekFrom::Start(offset)).await?;
        f.read(buf).await
    }

    async fn truncate(&mut self, len: u64) -> io::Result<()> {
        let f = self.file.as_mut().ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "file closed"))?;
        f.set_len(len).await
    }

    async fn read_checkpoint(&mut self) -> io::Result<Option<Vec<u8>>> {
        match tokio::fs::read(&self.ckpt_path).await {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn write(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        let f = self.file.as_mut().ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "file closed"))?;
        f.seek(std::io::SeekFrom::Start(offset)).await?;
        f.write_all(data).await?;
        let total_written = offset + data.len() as u64;
        eprintln!("[progress] {total_written}");
        Ok(())
    }

    async fn save_checkpoint(&mut self, meta_bytes: &[u8]) -> io::Result<()> {
        tokio::fs::write(&self.ckpt_path, meta_bytes).await
    }

    async fn clear_checkpoint(&mut self) -> io::Result<()> {
        match tokio::fs::remove_file(&self.ckpt_path).await {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    fn on_start(&mut self, start: TransferStart) {
        eprintln!("[firmware-hub] transfer start: {start:?}");
    }
}

pub async fn history(model: &str, region: &str) -> Result<String> {
    let client = FusClient::new().map_err(|e| BridgeError::Internal(e.to_string()))?;
    let info = client.fetch_history(model, region).await.map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e.to_string())))?;
    let json = serde_json::json!({
        "latest": info.latest,
        "previous": info.previous,
        "beta": info.beta,
    });
    Ok(serde_json::to_string(&json)?)
}

pub async fn info(model: &str, region: &str, version: &str) -> Result<String> {
    let client = FusClient::new().map_err(|e| BridgeError::Internal(e.to_string()))?;
    let bin_info = client.fetch_binary_info(model, region, version).await.map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e.to_string())))?;
    let json = serde_json::json!({
        "version": bin_info.version(),
        "filename": bin_info.filename(),
        "decrypted_filename": bin_info.decrypted_filename(),
        "size_bytes": bin_info.encrypted_size(),
        "model": model,
        "region": region,
    });
    Ok(serde_json::to_string(&json)?)
}

pub async fn download(model: &str, region: &str, version: &str, out_path: &str) -> Result<String> {
    let client = FusClient::new().map_err(|e| BridgeError::Internal(e.to_string()))?;
    eprintln!("[firmware-hub] fetching binary info for {model} ({region}) v{version}...");
    let bin_info = client.fetch_binary_info(model, region, version).await.map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e.to_string())))?;
    eprintln!("[firmware-hub] initializing download session (size: {} bytes)...", bin_info.encrypted_size());
    let session = client.init_download(bin_info).await.map_err(|e| BridgeError::Protocol(crate::error::ProtocolError::UnexpectedResponse(e.to_string())))?;
    
    let target_path = PathBuf::from(out_path);
    let final_path = if target_path.is_dir() {
        target_path.join(session.info().decrypted_filename())
    } else {
        target_path
    };

    eprintln!("[firmware-hub] starting download and decryption into {}...", final_path.display());
    let mut sink = FileSink::new(&final_path).await?;
    let config = TransferConfig::default();
    let fingerprint = session.info().fingerprint();

    transfer_resumable(&session, &mut sink, fingerprint, &config, std::future::pending()).await
        .map_err(|e| BridgeError::Io(format!("transfer failed: {e}")))?;

    eprintln!("[firmware-hub] download & decryption completed successfully: {}", final_path.display());
    Ok(final_path.to_string_lossy().to_string())
}
