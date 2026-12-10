//! What one node can deliver with: the secret refs it holds and whether it can send email.
//! Each node writes only its own row, so channels can tell whether anyone could deliver them.

use super::{ChannelTarget, NotifyError, channel::check_ref};
use crate::ids::NodeId;
use crate::time::TimestampMs;

/// The most refs one node advertises.
pub const MAX_NODE_REFS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeNotifiers {
    pub node_id: NodeId,
    /// Names of the secret files the node holds (`slack_url_ref` and friends).
    pub refs: Vec<String>,
    /// The node has an SMTP transport.
    pub email: bool,
    pub updated_at: TimestampMs,
}

impl NodeNotifiers {
    pub fn validate(&self) -> Result<(), NotifyError> {
        if self.refs.len() > MAX_NODE_REFS {
            return Err(NotifyError::Invalid(format!(
                "a node advertises at most {MAX_NODE_REFS} refs"
            )));
        }
        for r in &self.refs {
            check_ref("ref", r).map_err(|e| NotifyError::Invalid(e.to_string()))?;
        }
        let mut seen: Vec<&String> = self.refs.iter().collect();
        seen.sort();
        seen.dedup();
        if seen.len() != self.refs.len() {
            return Err(NotifyError::Invalid("refs must be distinct".into()));
        }
        Ok(())
    }
}

/// Whether a node with these notifiers can deliver to `target`: it holds the secret ref the
/// channel names, or has SMTP. A webhook without a signing secret needs nothing. Shared by the
/// dispatcher (who delivers) and the channel service (who could).
pub fn holds(target: &ChannelTarget, node: &NodeNotifiers) -> bool {
    let has = |r: &String| node.refs.contains(r);
    match target {
        ChannelTarget::Webhook {
            secret_ref: None, ..
        } => true,
        ChannelTarget::Webhook {
            secret_ref: Some(r),
            ..
        } => has(r),
        ChannelTarget::Slack { url_ref } | ChannelTarget::Discord { url_ref } => has(url_ref),
        ChannelTarget::Email { .. } => node.email,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn node(refs: &[&str]) -> NodeNotifiers {
        NodeNotifiers {
            node_id: NodeId::from_uuid(Uuid::from_u128(1)),
            refs: refs.iter().map(ToString::to_string).collect(),
            email: true,
            updated_at: TimestampMs(1),
        }
    }

    #[test]
    fn refs_are_bounded_patterned_and_distinct() {
        assert!(node(&[]).validate().is_ok());
        assert!(node(&["slack-ops", "a_1"]).validate().is_ok());
        let max: Vec<String> = (0..MAX_NODE_REFS).map(|i| format!("r{i}")).collect();
        let max: Vec<&str> = max.iter().map(String::as_str).collect();
        assert!(node(&max).validate().is_ok());
        let mut over = max.clone();
        over.push("one-more");
        assert!(node(&over).validate().is_err());
        for bad in ["", "Upper", "-lead", "has space", &"a".repeat(65)] {
            assert!(node(&[bad]).validate().is_err(), "{bad:?}");
        }
        assert!(node(&["a".repeat(64).as_str()]).validate().is_ok());
        assert!(node(&["dup", "dup"]).validate().is_err());
    }

    #[test]
    fn holds_needs_the_named_ref_or_smtp() {
        let hook = |secret_ref: Option<&str>| ChannelTarget::Webhook {
            url: "https://example.com/h".into(),
            secret_ref: secret_ref.map(Into::into),
        };
        let slack = ChannelTarget::Slack {
            url_ref: "ops".into(),
        };
        let mail = ChannelTarget::Email {
            to: vec!["a@b.c".into()],
        };
        let bare = NodeNotifiers {
            email: false,
            ..node(&[])
        };
        assert!(holds(&hook(None), &bare));
        assert!(!holds(&hook(Some("sig")), &bare));
        assert!(holds(&hook(Some("sig")), &node(&["sig"])));
        assert!(!holds(&slack, &node(&["other"])));
        assert!(holds(&slack, &node(&["ops"])));
        assert!(!holds(&mail, &bare));
        assert!(holds(&mail, &node(&[])));
    }
}
