use std::io::{self, Read, Seek, SeekFrom};

/// Upper bound of bytes read from one file in the metadata phase.
pub const MAX_META_READ: u64 = 256 * 1024;

/// Extra read allowance for XMP / IPTC packets (TIFF tags 700 / 33723) that live outside the IFD tables.
/// Callers reading TIFF-family files should construct `BoundedReader` with `MAX_META_READ + MAX_XMP_READ`.
pub const MAX_XMP_READ: u64 = 2 * 1024 * 1024;

/// Largest single targeted read accepted by `read_exact_at`.
const MAX_READ_AT: usize = 16 * 1024 * 1024;

/// Wraps a reader, counts the bytes read and refuses to read beyond `limit`.
pub struct BoundedReader<R: Read + Seek> {
    inner: R,
    limit: u64,
    read: u64,
}

impl<R: Read + Seek> BoundedReader<R> {
    pub fn new(inner: R, limit: u64) -> Self {
        Self { inner, limit, read: 0 }
    }

    pub fn bytes_read(&self) -> u64 {
        self.read
    }
}

impl<R: Read + Seek> Read for BoundedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.limit.saturating_sub(self.read);
        if remaining == 0 && !buf.is_empty() {
            return Err(io::Error::other("metadata read limit exceeded"));
        }
        let cap = buf.len().min(usize::try_from(remaining).unwrap_or(usize::MAX));
        let n = self.inner.read(&mut buf[..cap])?;
        self.read += n as u64;
        Ok(n)
    }
}

impl<R: Read + Seek> Seek for BoundedReader<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

/// Seeks to `offset` and reads exactly `len` bytes. Rejects `len` above 16 MiB.
pub fn read_exact_at<R: Read + Seek>(r: &mut R, offset: u64, len: usize) -> io::Result<Vec<u8>> {
    if len > MAX_READ_AT {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "read length too large"));
    }
    r.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn huge_length_is_rejected() {
        assert!(read_exact_at(&mut Cursor::new(vec![0u8; 10]), 0, 0xFFFF_FFFF).is_err());
    }

    #[test]
    fn limit_is_enforced() {
        let mut r = BoundedReader::new(Cursor::new(vec![0u8; 100]), 10);
        let mut b = [0u8; 20];
        assert_eq!(r.read(&mut b).unwrap(), 10);
        assert!(r.read(&mut b).is_err());
        assert_eq!(r.bytes_read(), 10);
    }
}
