//! Agents that change the running editor: the grant per thread, and the Ask field.

use crate::controller::Controller;

impl Controller {
    /// Hands a wish from the Ask field to the live agent, without opening the Studio.
    pub(crate) fn ask_live_agent(&mut self, _text: String) -> Result<(), String> {
        Err("Asking an agent from here is not ready yet".into())
    }
}
