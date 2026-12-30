//! Streaming encrypt/decrypt file pipelines.

mod assign_node_id;
mod chunk_size;
mod decrypt_file;
mod destination_file;
mod encrypt_file;
mod encrypted_file;
pub(crate) mod exif;
pub(crate) mod source_file;
#[cfg(test)]
pub(crate) mod test_images;

pub(crate) use assign_node_id::assign_node_id;
pub(crate) use chunk_size::read_chunk_size_bytes;
pub use decrypt_file::{
    decrypt_epoch_file, decrypt_epoch_file_to_memory, decrypt_file, decrypt_file_range_to_memory,
    decrypt_file_to_memory,
};
pub(crate) use destination_file::save_contents;
pub use encrypt_file::{encrypt_bytes, encrypt_file};
pub(crate) use encrypted_file::{EncryptedChunk, EncryptedFile, LARGEST_BLOB_BYTES, Progress};
