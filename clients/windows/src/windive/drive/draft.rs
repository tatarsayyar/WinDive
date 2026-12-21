//! An insertion is one deliberate operation, independent of the source of
//! the request. Never focus a guessed control or replay an unconfirmed send.
use super::{Drive, SeqCst, superseded};
use crate::duplex::TextWitness;
use serde_json::{Value, json};

fn receipt(sent: bool, verified: Option<bool>) -> Value {
    json!({"sent":sent,"verified":verified.map_or(json!("unknown"),Value::Bool)})
}

impl Drive {
    pub(super) fn text_result(&self) -> Value {
        receipt(self.sent_text, self.text_proof)
    }

    pub(super) fn type_text(&mut self, text: &str, address: bool) -> Result<(), String> {
        self.sent_text = false;
        self.verified_note = false;
        self.text_proof = None;
        self.check(true)?;
        let field = TextWitness::begin(text, address)?;
        let batch = field.can_batch();
        self.check(true)?;
        self.edit_risk = Some(crate::scene::window());
        self.input.type_text(text, batch, || {
            field.valid()
                && !self.stop.load(SeqCst)
                && !superseded(
                    self.remote,
                    self.current,
                    self.sequence.load(SeqCst),
                    self.epoch,
                    self.generation.load(SeqCst),
                )
                && self
                    .origin
                    .as_ref()
                    .is_none_or(|o| if self.remote { o.input_valid() } else { o.valid() })
        })?;
        self.sent_text = true;
        self.text_proof = field.verify(text);
        self.verified_note = self.text_proof == Some(true);
        if address && !self.verified_note {
            // Unverified input is not a license to press Enter or send it twice.
            return Err("Не удалось проверить введённый адрес. Переход отменён.".into());
        }
        Ok(())
    }
}

#[test]
fn proof_is_independent_of_dispatch() {
    assert_eq!(receipt(true, None), json!({"sent":true,"verified":"unknown"}));
    assert_eq!(receipt(true, Some(false))["verified"], false);
    assert_eq!(receipt(true, Some(true))["verified"], true);
}
