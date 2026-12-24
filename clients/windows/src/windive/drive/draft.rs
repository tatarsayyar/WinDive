//! An insertion is one deliberate operation, independent of the source of
//! the request. Never focus a guessed control or replay an unconfirmed send.
use super::{Drive, SeqCst, superseded};
use crate::duplex::TextWitness;
use serde_json::{Value, json};

// An explicit draft goes only to the already focused editor. Reserve the
// incomplete command too, so it never falls through to a remote planner.
pub(super) fn request(task: &str) -> Option<&str> {
    let task = task.trim();
    let (verb, text) = task.split_once([' ', ':', ',']).unwrap_or((task, ""));
    matches!(verb.to_lowercase().as_str(), "черновик" | "draft").then(|| text.trim_start())
}

fn receipt(sent: bool, verified: Option<bool>) -> Value {
    json!({"sent":sent,"verified":verified.map_or(json!("unknown"),Value::Bool)})
}

impl Drive {
    pub(super) fn draft(&mut self, text: &str) -> Result<(), String> {
        if text.is_empty() || text.chars().any(char::is_control) {
            return Err("После слова «черновик» произнесите текст одной строкой.".into());
        }
        self.type_text(text, false)?;
        let label = if self.text_proof == Some(true) {
            "Черновик вставлен без отправки."
        } else {
            "Проверьте черновик. Ввод не подтверждён и не будет повторён."
        };
        self.result = Some(label.into());
        self.caption = Some((crate::scene::window(), label.into(), None));
        Ok(())
    }

    pub(super) fn text_result(&self) -> Value {
        receipt(self.sent_text, self.text_proof)
    }

    pub(super) fn type_text(&mut self, text: &str, address: bool) -> Result<(), String> {
        self.sent_text = false;
        self.verified_note = false;
        self.text_proof = None;
        self.visual_edit = false;
        self.check(true)?;
        let mut field = TextWitness::begin(text, address)?;
        let scalar = self.planned && !field.address() && field.scalar_target(text);
        self.visual_edit = self.planned && field.visual_edit();
        if scalar {
            self.execute(&json!({"action":"press","value":"ctrl+a"}), [0.;4])?;
            self.wait(35)?;
            if !field.valid() { return Err("Поле ввода сменилось.".into()); }
        }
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
        use crate::diagnostic::{effect, Effect};
        effect(Effect::TextSent);
        self.text_proof = field.verify(text);
        effect(match self.text_proof {
            Some(true) => Effect::TextVerified,
            Some(false) => Effect::TextMismatch,
            None => Effect::TextUnknown,
        });
        self.verified_note = self.text_proof == Some(true);
        // A spinner may expose its previous committed value until blur. The
        // planner must inspect a fresh frame, not resend or assume success.
        if field.address() && !self.verified_note {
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
