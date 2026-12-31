//! The home list: where messages nobody asked for go. The user's home is an ordered
//! list of platform owner refs (`[channels] home`); a proactive message tries them in
//! order and stops at the first that takes it.

use letopis_core::chat::{ChannelRef, MessageRef, Outbound};
use letopis_core::error::ChatError;
use letopis_core::ports::ChatGateway;

/// Sends one proactive message to the first home that takes it. `make` builds the
/// message for a given home ref (it sets the channel). A failed home is logged with its
/// platform and the next is tried; the later ones are never used once one has worked.
///
/// A send that errors **after** delivering (a timeout on the reply, say) counts as failed, so
/// the next home is tried and the user can get the message twice; one lost message would be
/// worse than a duplicate.
///
/// # Errors
///
/// The last home's [`ChatError`] when every home failed; [`ChatError::Refused`] when the
/// list is empty (callers check for "no home" first and keep their no-home behaviour).
pub async fn send_home(
    chat: &dyn ChatGateway,
    home: &[ChannelRef],
    make: impl Fn(&ChannelRef) -> Outbound,
) -> Result<MessageRef, ChatError> {
    let mut last = ChatError::Refused("no home channel".to_string());
    for channel in home {
        match chat.send(make(channel)).await {
            Ok(target) => return Ok(target),
            Err(error) => {
                tracing::warn!(
                    platform = channel.platform().unwrap_or("unknown"),
                    error = %error,
                    "a home channel did not take the message; trying the next"
                );
                last = error;
            }
        }
    }
    Err(last)
}
