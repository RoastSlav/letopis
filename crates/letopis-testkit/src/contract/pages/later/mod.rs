//! The pages contract's later tests: the retraction hook (a block goes in code
//! when the items behind it die), the superseded retraction, the waiting-on item filter
//! and the page proposal kind end to end. Registered under the `pages` group
//! (re-exported by [`super`]); the generated tests call them as `pages::<name>`.
//! Split by theme to stay under R7: the retraction tests in [`retraction`], the
//! waiting filter and the page proposal in [`filter_and_proposal`], the user marker
//! tests in [`owner`].

mod filter_and_proposal;
pub use filter_and_proposal::*;

mod owner;
pub use owner::*;

mod retraction;
pub use retraction::*;

pub(super) use super::{
    FullStore, T0, T1, T2, create, create_decision, create_item, create_waiting, make_page,
};
