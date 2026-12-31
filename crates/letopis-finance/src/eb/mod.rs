//! The Enable Banking adapter behind [`crate::provider::Provider`].

mod client;
mod errors;
mod tx;
mod types;

pub use client::EnableBankingClient;
