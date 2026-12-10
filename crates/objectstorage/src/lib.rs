//! The Origin Cloud objectstorage API: buckets: the containers of S3-compatible object storage, which S3 clients address by the bucket's name alone.
//!
//! The clients are generated from the API definitions, `origincloud.objectstorage`;
//! what they share, such as credentials, retries and errors, is in
//! [`origincloud_core`].

mod generated;

pub use generated::*;
