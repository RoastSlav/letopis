//! The collector's sources: one module per local data source, each turning its files
//! into collect records. Firefox history;: folders (the document archive);
//! the chat exports (ChatGPT, Claude, Discord) and their shared record.

pub mod chat;
pub mod chatgpt;
pub mod claude;
pub mod discord;
pub mod firefox;
pub mod folders;
