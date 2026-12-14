//! The Origin Cloud kubernetes API: managed Kubernetes: clusters whose control plane Origin runs and keeps highly available, with worker nodes of your own.
//!
//! The clients are generated from the API definitions, `origincloud.kubernetes`;
//! what they share, such as credentials, retries and errors, is in
//! [`origincloud_core`].

mod generated;

pub use generated::*;
