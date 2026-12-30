//! The file that a decrypted file is saved to.

use std::path::{Path, PathBuf};

use tokio::fs::File;
use tokio::io::{AsyncWriteExt, BufWriter};
use uuid::Uuid;

use crate::platform::confirm_written::confirm_written;
use crate::storage::error::StorageError;

/// A file that is being saved to the place that the user chose.
///
/// It has a random name in the same folder until it is complete. So no other file is touched, and a file
/// that already has the chosen name stays as it is if something fails. Without [`Self::finish`], what was
/// written is removed.
pub(super) struct DestinationFile<'a> {
    destination: &'a Path,
    // Before the temporary file, because fields are dropped in this order: it is closed, and then removed.
    writer: BufWriter<File>,
    temporary_file: TemporaryFile,
}

/// Removes the file when it is dropped. After a rename there is nothing left to remove.
struct TemporaryFile(PathBuf);

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        match std::fs::remove_file(&self.0) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                tracing::warn!(%error, "a file that wasn't saved completely stays in the chosen folder");
            }
            _ => {}
        }
    }
}

impl<'a> DestinationFile<'a> {
    /// Starts a file that will be saved as `destination`.
    pub(super) async fn create(destination: &'a Path) -> Result<Self, StorageError> {
        let temporary_path = random_path_next_to(destination);
        let file = File::create_new(&temporary_path).await.map_err(io_error)?;
        Ok(Self {
            destination,
            writer: BufWriter::new(file),
            temporary_file: TemporaryFile(temporary_path),
        })
    }

    /// Adds `contents` to the end of the file.
    pub(super) async fn write(&mut self, contents: &[u8]) -> Result<(), StorageError> {
        self.writer.write_all(contents).await.map_err(io_error)
    }

    /// Gives the complete file its own name, and replaces a file that already has it, in one step.
    pub(super) async fn finish(mut self) -> Result<(), StorageError> {
        self.writer.flush().await.map_err(io_error)?;
        let file = self.writer.into_inner().into_std().await;
        // This also closes the file.
        tokio::task::spawn_blocking(move || confirm_written(&file))
            .await
            .map_err(|error| StorageError::Io(error.to_string()))?
            .map_err(io_error)?;
        tokio::fs::rename(&self.temporary_file.0, self.destination)
            .await
            .map_err(io_error)
    }
}

/// Saves the whole contents of a file as `destination`.
pub(crate) async fn save_contents(destination: &Path, contents: &[u8]) -> Result<(), StorageError> {
    let mut file = DestinationFile::create(destination).await?;
    file.write(contents).await?;
    file.finish().await
}

/// Returns a new name in the folder of `destination`.
fn random_path_next_to(destination: &Path) -> PathBuf {
    let name = format!(".arx-runa-decrypt-{}.tmp", Uuid::new_v4().hyphenated());
    destination
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(name)
}

fn io_error(error: std::io::Error) -> StorageError {
    StorageError::Io(error.to_string())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::DestinationFile;

    /// Returns the names of the files in a folder.
    fn names_in(directory: &Path) -> Vec<String> {
        std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    /// Verifies that a file that isn't finished leaves no decrypted contents, and keeps the old file.
    #[tokio::test]
    async fn test_destination_file_dropped_before_finish_leaves_only_the_old_file() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("photo.jpg");
        std::fs::write(&destination, b"old").unwrap();

        let mut file = DestinationFile::create(&destination).await.unwrap();
        file.write(&[7; 100_000]).await.unwrap();
        assert_eq!(names_in(directory.path()).len(), 2);
        drop(file);

        assert_eq!(names_in(directory.path()), ["photo.jpg"]);
        assert_eq!(std::fs::read(&destination).unwrap(), b"old");
    }

    /// Verifies that a finished file replaces the old one, and leaves nothing else.
    #[tokio::test]
    async fn test_destination_file_finish_replaces_the_old_file() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("photo.jpg");
        std::fs::write(&destination, b"old").unwrap();

        let mut file = DestinationFile::create(&destination).await.unwrap();
        file.write(b"new ").await.unwrap();
        file.write(b"photo").await.unwrap();
        file.finish().await.unwrap();

        assert_eq!(names_in(directory.path()), ["photo.jpg"]);
        assert_eq!(std::fs::read(&destination).unwrap(), b"new photo");
    }
    /// Verifies that a file that can't be replaced isn't moved away first. Here a folder has its name.
    #[tokio::test]
    async fn test_destination_file_failed_finish_leaves_everything_as_it_was() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("photos");
        std::fs::create_dir(&destination).unwrap();
        std::fs::write(destination.join("photo.jpg"), b"old").unwrap();

        let mut file = DestinationFile::create(&destination).await.unwrap();
        file.write(b"new").await.unwrap();
        let result = file.finish().await;

        assert!(result.is_err(), "{result:?}");
        assert_eq!(names_in(directory.path()), ["photos"]);
        assert_eq!(names_in(&destination), ["photo.jpg"]);
    }
}
