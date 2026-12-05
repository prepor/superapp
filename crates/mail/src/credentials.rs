//! Re-exports the shared credential store from `superapp-accounts` so Mail, Calendar,
//! Desktop, Android JNI, and tests share one encrypted vault & Keystore boundary.

pub use superapp_accounts::credentials::*;
