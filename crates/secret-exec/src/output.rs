//! Reading saved output back.

use std::path::Path;

use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

/// Output as shown to the model.
#[derive(Debug, PartialEq, Eq)]
pub struct Excerpt {
    pub text: String,
    /// Some of the middle was left out.
    pub cut: bool,
}

async fn read(file: &mut File, from: u64, count: u64) -> std::io::Result<Vec<u8>> {
    file.seek(std::io::SeekFrom::Start(from)).await?;
    let mut bytes = Vec::new();
    file.take(count).read_to_end(&mut bytes).await?;
    Ok(bytes)
}

/// The beginning and the end, where the important parts usually are, in
/// about `limit` bytes.
pub async fn excerpt(path: &Path, limit: u64) -> std::io::Result<Excerpt> {
    let mut file = File::open(path).await?;
    let size = file.metadata().await?.len();
    if size <= limit {
        let bytes = read(&mut file, 0, limit).await?;
        return Ok(Excerpt {
            text: String::from_utf8_lossy(&bytes).into_owned(),
            cut: false,
        });
    }
    let (head, tail) = (limit / 3, limit - limit / 3);
    let start = read(&mut file, 0, head).await?;
    let end = read(&mut file, size - tail, tail).await?;
    let left_out = size - head - tail;
    let text = format!(
        "{}\n[... {left_out} bytes left out ...]\n{}",
        String::from_utf8_lossy(&start),
        String::from_utf8_lossy(&end)
    );
    Ok(Excerpt { text, cut: true })
}

/// The last `limit` bytes, going back into the file before this one.
pub async fn tail(path: &Path, limit: u64) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    for path in [crate::older(path), path.to_owned()] {
        match File::open(&path).await {
            Ok(mut file) => {
                let size = file.metadata().await?.len();
                bytes.extend(read(&mut file, size.saturating_sub(limit), limit).await?);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    let from = bytes.len().saturating_sub(limit as usize);
    Ok(String::from_utf8_lossy(&bytes[from..]).into_owned())
}

/// Up to `limit` bytes from `offset`, and where the next page starts, if any.
pub async fn page(path: &Path, offset: u64, limit: u64) -> std::io::Result<(String, Option<u64>)> {
    let mut file = File::open(path).await?;
    let size = file.metadata().await?.len();
    let mut bytes = read(&mut file, offset, limit).await?;
    if offset + (bytes.len() as u64) < size {
        // Do not cut a character in two, if this is text at all.
        if let Err(error) = std::str::from_utf8(&bytes)
            && error.error_len().is_none()
            && error.valid_up_to() > 0
        {
            bytes.truncate(error.valid_up_to());
        }
    }
    let end = offset + bytes.len() as u64;
    let next = (end < size && !bytes.is_empty()).then_some(end);
    Ok((String::from_utf8_lossy(&bytes).into_owned(), next))
}
