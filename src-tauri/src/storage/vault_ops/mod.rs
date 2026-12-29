//! File upload and download orchestration for storage pipelines.

mod delete_directory;
mod delete_file;
mod download_file;
mod epoch_flush;
mod prepare_vault_storage;
mod root_folder;

mod routing;
mod upload_file;

pub use delete_directory::delete_directory;
pub use delete_file::delete_file;
pub use download_file::{download_file, download_file_range_to_memory, download_file_to_memory};
pub use epoch_flush::flush_epoch_buffer;
pub(crate) use epoch_flush::{group_small_files, pack_into_blob};
pub use prepare_vault_storage::prepare_vault_storage;
pub use root_folder::get_or_create_root;

pub use routing::{RouteDecision, decide};
pub(crate) use upload_file::encrypt_new_file;
pub use upload_file::{UploadedFile, upload_file};
