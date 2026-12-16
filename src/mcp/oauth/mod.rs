pub mod discovery;
pub mod flow;
pub mod store;
#[cfg(test)]
mod tests;

#[cfg(test)]
pub use discovery::{discover_oauth_metadata, parse_www_authenticate};

#[cfg(test)]
pub(crate) use flow::handle_callback_http_stream;
#[cfg(test)]
pub use flow::{extract_code_from_redirect_url, CallbackParseError};
pub use flow::{refresh_access_token, run_oauth_sign_in, SignInOptions, DEFAULT_CALLBACK_TIMEOUT};
pub use store::{CredentialStore, StoredCredentials, TrustStore, EXPIRY_SKEW_SECS};
