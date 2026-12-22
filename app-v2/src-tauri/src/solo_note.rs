//! A pending Solo change travels with the next eligible prompt, under the
//! same metadata lock and delivery acknowledgement as a shell handoff.
use crate::{yaml_remove, yaml_set_string, yaml_value};
use serde::{Deserialize, Serialize};
use serde_yaml::Mapping;

const PENDING: &str = "solo-note-pending";
const END: &str = "\n</KOTA_SOLO>\n\n";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Note {
    On,
    Off,
}

pub(crate) fn reset_for_fresh_session(yaml: &mut Mapping) {
    if yaml_value::<bool>(yaml, "solo") == Some(true) {
        yaml_set_string(yaml, PENDING, "on");
    } else {
        yaml_remove(yaml, PENDING);
    }
}

pub(crate) fn pending(yaml: &Mapping) -> Option<Note> {
    yaml_value(yaml, PENDING)
}

impl Note {
    fn header(self) -> &'static str {
        match self {
            Self::On => "<KOTA_SOLO v=\"1\" state=\"on\">\n",
            Self::Off => "<KOTA_SOLO v=\"1\" state=\"off\">\n",
        }
    }

    pub(crate) fn text(self) -> &'static str {
        match self {
            Self::On => "The user has put this conversation in Solo mode for now. Work with the user directly: you do not need to go through teammates or other projects, and your agent bus messages and BBS posts are switched off until the user ends Solo mode. If a step needs a teammate, tell the user and let the user decide.",
            Self::Off => "The user has ended Solo mode for this conversation. Normal communication with teammates and other projects is back. Messages that teammates sent you during Solo mode were not delivered; they are in the room history, marked not delivered. Read them if you need them.",
        }
    }

    pub(crate) fn block(self) -> String {
        format!("{}{}{END}", self.header(), self.text())
    }

    pub(crate) fn clear_if_current(self, yaml: &mut Mapping) -> bool {
        // A toggle can cancel the pending note while it is in flight. The
        // delivered note now determines what the agent knows.
        match (self, yaml_value::<bool>(yaml, "solo") == Some(true)) {
            (Self::On, false) => yaml_set_string(yaml, PENDING, "off"),
            (Self::Off, true) => yaml_set_string(yaml, PENDING, "on"),
            _ => return yaml.remove(PENDING).is_some(),
        }
        true
    }
}

/// Only peel a complete generated prefix. Quoted or edited tags stay visible.
pub(crate) fn split_inline(input: &str) -> Option<(Note, &str)> {
    [Note::On, Note::Off].into_iter().find_map(|note| {
        let rest = input
            .strip_prefix(note.header())?
            .strip_prefix(note.text())?
            .strip_prefix(END)?;
        Some((note, rest))
    })
}
