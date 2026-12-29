//! Reads the user's own files, which can be on a slow drive or on one that no longer answers.
//!
//! `on_data` is called for each piece of data that arrives. The automatic lock goes by that: a slow drive doesn't
//! let it stop an upload, but one that hangs does. So read a file that is added to the vault only from here.

use std::io::{ErrorKind, Read};
use std::path::Path;

use tokio::io::{AsyncRead, AsyncReadExt as _};
use zeroize::Zeroizing;

use crate::storage::error::StorageError;

/// The most that is read before `on_data` is called.
const PIECE: usize = 2 * 1024 * 1024;

/// Fills `buffer`, unless the file ends first. Returns how many bytes were read.
pub(crate) async fn read_into(
    source: &mut (impl AsyncRead + Unpin),
    buffer: &mut [u8],
    on_data: &(dyn Fn() + Send + Sync),
) -> Result<usize, StorageError> {
    let mut filled = 0;
    while filled < buffer.len() {
        let read_now = source
            .read(&mut buffer[filled..])
            .await
            .map_err(|error| StorageError::Io(error.to_string()))?;
        if read_now == 0 {
            break;
        }
        filled += read_now;
        on_data();
    }
    Ok(filled)
}

/// Reads a whole file into memory that is wiped after use.
///
/// Not with `tokio::fs::File`: that copies everything through a buffer of its own, which isn't wiped. And not
/// with `tokio::fs::read`: that doesn't say if data still arrives.
pub(crate) async fn read_all(
    path: &Path,
    on_data: &(dyn Fn() + Send + Sync),
) -> Result<Zeroizing<Vec<u8>>, StorageError> {
    let path = path.to_path_buf();
    let (mut file, mut contents) = on_blocking_thread(move || {
        let file = std::fs::File::open(path)?;
        let size = usize::try_from(file.metadata()?.len()).map_err(std::io::Error::other)?;
        // One byte more, so that the end is found without making room for more.
        Ok((file, empty_buffer(size.saturating_add(1))?))
    })
    .await?;
    loop {
        let read;
        (file, contents, read) = on_blocking_thread(move || {
            let read = read_piece(&mut file, &mut contents)?;
            Ok((file, contents, read))
        })
        .await?;
        if read == 0 {
            return Ok(contents);
        }
        on_data();
    }
}

/// Adds the next piece of `file` to `contents`. Returns how many bytes were read, which is 0 at the end.
fn read_piece(file: &mut impl Read, contents: &mut Zeroizing<Vec<u8>>) -> std::io::Result<usize> {
    if contents.len() == contents.capacity() {
        // The file has grown. A vector that grows by itself leaves its old copy in memory.
        let mut larger = empty_buffer(contents.capacity().saturating_mul(2))?;
        larger.extend_from_slice(contents);
        *contents = larger;
    }
    let filled = contents.len();
    let end = contents.capacity().min(filled + PIECE);
    contents.resize(end, 0);
    let read = loop {
        match file.read(&mut contents[filled..]) {
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            result => break result,
        }
    };
    contents.truncate(filled + *read.as_ref().unwrap_or(&0));
    read
}

/// Returns an empty buffer with room for `size` bytes, or an error if there isn't enough memory.
fn empty_buffer(size: usize) -> std::io::Result<Zeroizing<Vec<u8>>> {
    let mut buffer = Vec::new();
    // `with_capacity` would end the app.
    buffer.try_reserve_exact(size)?;
    Ok(Zeroizing::new(buffer))
}

async fn on_blocking_thread<T: Send + 'static>(
    work: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> Result<T, StorageError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| StorageError::Io(error.to_string()))?
        .map_err(|error| StorageError::Io(error.to_string()))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use zeroize::Zeroizing;

    use super::{PIECE, empty_buffer, read_all, read_into, read_piece};

    #[tokio::test]
    async fn test_read_all_returns_the_whole_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("source");
        for size in [0, 1, PIECE - 1, PIECE, 2 * PIECE + 3] {
            let written: Vec<u8> = (0..size).map(|index| (index % 251) as u8).collect();
            std::fs::write(&path, &written).unwrap();
            let contents = read_all(&path, &|| {}).await.unwrap();
            assert!(*contents == written, "{size} bytes");
        }
    }

    /// A photo is read whole, so a huge file that starts like one can need more memory than there is. That may
    /// only stop the upload, not the app.
    #[test]
    fn test_empty_buffer_without_enough_memory_is_an_error() {
        empty_buffer(isize::MAX as usize - 1).unwrap_err();
    }

    /// A log file can grow while it is read.
    #[test]
    fn test_read_piece_makes_room_for_a_file_that_has_grown() {
        let written: Vec<u8> = (0..5000).map(|index| (index % 251) as u8).collect();
        let mut contents: Zeroizing<Vec<u8>> = empty_buffer(1).unwrap();
        let mut file = written.as_slice();
        while read_piece(&mut file, &mut contents).unwrap() > 0 {}
        assert_eq!(*contents, written);
    }

    /// The parts of a large file are read with this, so a short read may not look like the end.
    #[tokio::test]
    async fn test_read_into_fills_the_buffer_from_short_reads_and_reports_each() {
        let (mut writer, mut source) = tokio::io::duplex(4);
        let writing = tokio::spawn(async move {
            tokio::io::AsyncWriteExt::write_all(&mut writer, b"0123456789").await
        });
        let pieces = AtomicUsize::new(0);
        let on_data = || {
            pieces.fetch_add(1, Ordering::SeqCst);
        };

        let mut buffer = [0; 8];
        assert_eq!(
            read_into(&mut source, &mut buffer, &on_data).await.unwrap(),
            8
        );
        assert_eq!(&buffer, b"01234567");
        assert!(pieces.load(Ordering::SeqCst) >= 2);
        assert_eq!(
            read_into(&mut source, &mut buffer, &on_data).await.unwrap(),
            2
        );
        writing.await.unwrap().unwrap();
    }
}
