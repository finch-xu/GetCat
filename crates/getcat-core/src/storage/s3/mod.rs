//! S3-compatible object storage debugging and browser primitives.

pub mod profile;

pub use profile::{
    ProviderCapabilities, S3Jurisdiction, S3Operation, build_public_url, build_s3_url,
    capabilities, compatibility_warning_key, compute_endpoint, default_region,
};
