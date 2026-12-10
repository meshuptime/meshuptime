//! The reconciliation decision: what to do with the local Corrosion agent, given what was
//! observed. Pure and deterministic, so every rule is tested without processes; the
//! controller gathers the observation and carries out the actions.
//!
//! The rules guard against the failure modes the spec names:
//! - a revoked node stops its agent and never starts it again, and so does an API or worker
//!   member (it holds no replica);
//! - a crashed agent restarts with exponential backoff (1 s doubling to 5 min, reset after a
//!   minute of stable running), never in a tight loop;
//! - new credentials or a changed configuration restart the agent, at most once per cause
//!   every `restart_interval`;
//! - a changed bootstrap list alone is written without a restart while the agent has members
//!   (SWIM keeps membership once joined);
//! - an agent with no members while authorized peers are reachable is restarted once with
//!   fresh bootstrap peers after `isolation_after`, then asked to rejoin, then left alone
//!   with backoff;
//! - an inspection that fails (a slow or restarting agent) is never a reason to restart;
//! - restarts are decided against the configuration the running agent actually started with,
//!   so one that was rate-limited happens later instead of being forgotten;
//! - a start that fails its health or gate check backs off (1 s doubling to 5 min) before any
//!   new configuration is tried again; meanwhile the controller runs the last good one.

use crate::corrosion::{only_bootstrap_differs, recorded_credentials};
use crate::supervisor::AgentStatus;
use std::collections::BTreeMap;

pub const CRASH_BACKOFF_START_MS: i64 = 1_000;
pub const CRASH_BACKOFF_MAX_MS: i64 = 5 * 60 * 1000;
pub const STABLE_AFTER_MS: i64 = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Cause {
    Crash,
    Credentials,
    Configuration,
    Isolation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub restart_interval_ms: i64,
    pub isolation_after_ms: i64,
    pub rejoin_backoff_max_ms: i64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            restart_interval_ms: 120_000,
            isolation_after_ms: 60_000,
            rejoin_backoff_max_ms: 5 * 60 * 1000,
        }
    }
}

/// What the controller saw in one pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observation {
    pub now_ms: i64,
    pub agent: AgentStatus,
    /// The configuration file on disk (`None` when there is none yet).
    pub config_on_disk: Option<String>,
    /// The configuration the running agent started with (`None` when none runs).
    pub running_config: Option<String>,
    pub desired_config: String,
    /// The credentials fingerprint the desired configuration records.
    pub credentials: String,
    /// SWIM members the agent reports; `None` when it could not be asked.
    pub members: Option<usize>,
    /// Authorized full members this node verified in this pass.
    pub reachable_peers: usize,
    pub self_revoked: bool,
    /// This member holds a database replica (role full). API and worker members never run an
    /// agent: they use a full member's Corrosion API.
    pub runs_agent: bool,
}

/// What the controller remembers between passes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Memory {
    pub isolated_since_ms: Option<i64>,
    pub last_restart_ms: BTreeMap<Cause, i64>,
    pub crash_backoff_ms: i64,
    pub running_since_ms: Option<i64>,
    pub rejoined_at_ms: Option<i64>,
    pub rejoin_backoff_ms: i64,
    /// After a failed start or gate check: no new configuration is tried before this.
    pub config_retry_at_ms: Option<i64>,
    pub config_failures: u32,
}

impl Memory {
    /// A start or gate check failed: wait 1 s, doubling per failure, at most 5 min.
    pub fn start_failed(&mut self, now_ms: i64) {
        self.config_failures = self.config_failures.saturating_add(1);
        let backoff = (CRASH_BACKOFF_START_MS << (self.config_failures - 1).min(16))
            .min(CRASH_BACKOFF_MAX_MS);
        self.config_retry_at_ms = Some(now_ms + backoff);
    }

    pub fn start_succeeded(&mut self) {
        self.config_failures = 0;
        self.config_retry_at_ms = None;
    }

    fn waiting(&self, now_ms: i64) -> bool {
        self.config_retry_at_ms.is_some_and(|at| now_ms < at)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Write the desired configuration (validated, atomic).
    WriteConfig,
    Start,
    Restart(Cause),
    Stop,
    Rejoin,
}

fn allowed(memory: &Memory, cause: Cause, now_ms: i64, interval_ms: i64) -> bool {
    memory
        .last_restart_ms
        .get(&cause)
        .is_none_or(|at| now_ms - at >= interval_ms)
}

/// Decides this pass's actions and updates `memory` as if they succeed.
pub fn decide(obs: &Observation, memory: &mut Memory, settings: &Settings) -> Vec<Action> {
    let now = obs.now_ms;
    let mut actions = Vec::new();
    let config_differs = obs.config_on_disk.as_deref() != Some(obs.desired_config.as_str());
    let started_credentials = obs.running_config.as_deref().and_then(recorded_credentials);
    let running_only_bootstrap_differs = obs
        .running_config
        .as_deref()
        .is_some_and(|running| only_bootstrap_differs(running, &obs.desired_config));
    let running_differs = obs.running_config.as_deref() != Some(obs.desired_config.as_str());
    let waiting = memory.waiting(now);

    if obs.self_revoked || !obs.runs_agent {
        memory.isolated_since_ms = None;
        if matches!(obs.agent, AgentStatus::Running { .. }) {
            actions.push(Action::Stop);
        }
        return actions;
    }

    match &obs.agent {
        AgentStatus::Stopped => {
            if waiting {
                return actions;
            }
            if config_differs {
                actions.push(Action::WriteConfig);
            }
            actions.push(Action::Start);
            memory.running_since_ms = Some(now);
        }
        AgentStatus::Exited { .. } => {
            let backoff = memory.crash_backoff_ms.max(CRASH_BACKOFF_START_MS);
            if !waiting && allowed(memory, Cause::Crash, now, backoff) {
                if config_differs {
                    actions.push(Action::WriteConfig);
                }
                actions.push(Action::Start);
                memory.last_restart_ms.insert(Cause::Crash, now);
                memory.crash_backoff_ms = (backoff * 2).min(CRASH_BACKOFF_MAX_MS);
                memory.running_since_ms = Some(now);
            }
        }
        AgentStatus::Running { .. } => {
            if memory
                .running_since_ms
                .is_none_or(|since| now - since >= STABLE_AFTER_MS)
            {
                memory.crash_backoff_ms = CRASH_BACKOFF_START_MS;
            }
            let credentials_changed =
                started_credentials.as_deref() != Some(obs.credentials.as_str());
            if credentials_changed && !waiting {
                if config_differs {
                    actions.push(Action::WriteConfig);
                }
                if allowed(
                    memory,
                    Cause::Credentials,
                    now,
                    settings.restart_interval_ms,
                ) {
                    actions.push(Action::Restart(Cause::Credentials));
                    memory.last_restart_ms.insert(Cause::Credentials, now);
                    memory.running_since_ms = Some(now);
                }
                memory.isolated_since_ms = None;
                return actions;
            }
            if running_differs && !running_only_bootstrap_differs && !waiting {
                if config_differs {
                    actions.push(Action::WriteConfig);
                }
                if allowed(
                    memory,
                    Cause::Configuration,
                    now,
                    settings.restart_interval_ms,
                ) {
                    actions.push(Action::Restart(Cause::Configuration));
                    memory.last_restart_ms.insert(Cause::Configuration, now);
                    memory.running_since_ms = Some(now);
                }
                memory.isolated_since_ms = None;
                return actions;
            }
            if config_differs && !waiting {
                // Only the bootstrap list changed: it is read at startup, so writing it now is
                // enough for the next start; restart only when isolated (below).
                actions.push(Action::WriteConfig);
            }
            match obs.members {
                Some(0) if obs.reachable_peers > 0 => {
                    let since = *memory.isolated_since_ms.get_or_insert(now);
                    if now - since >= settings.isolation_after_ms {
                        let restarted_at = memory.last_restart_ms.get(&Cause::Isolation).copied();
                        let restarted_this_episode = restarted_at.is_some_and(|at| at >= since);
                        if !restarted_this_episode {
                            if allowed(memory, Cause::Isolation, now, settings.restart_interval_ms)
                            {
                                actions.push(Action::Restart(Cause::Isolation));
                                memory.last_restart_ms.insert(Cause::Isolation, now);
                                memory.running_since_ms = Some(now);
                            }
                        } else if restarted_at
                            .is_some_and(|at| now - at >= settings.isolation_after_ms)
                        {
                            let backoff = memory.rejoin_backoff_ms.max(settings.isolation_after_ms);
                            if memory.rejoined_at_ms.is_none_or(|at| now - at >= backoff) {
                                actions.push(Action::Rejoin);
                                memory.rejoined_at_ms = Some(now);
                                memory.rejoin_backoff_ms =
                                    (backoff * 2).min(settings.rejoin_backoff_max_ms);
                            }
                        }
                    }
                }
                Some(_) => {
                    memory.isolated_since_ms = None;
                    memory.rejoin_backoff_ms = 0;
                }
                // Could not ask, or nobody to talk to: neither is a reason to act.
                None => {}
            }
        }
    }
    actions
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running() -> AgentStatus {
        AgentStatus::Running {
            pid: 42,
            adopted: false,
        }
    }

    /// A rendered configuration recording `credentials`, with `bootstrap` peers.
    fn config(credentials: &str, bootstrap: &[&str], address: &str) -> String {
        let peers: Vec<String> = bootstrap.iter().map(|b| format!("\"{b}\"")).collect();
        format!(
            "# credentials {credentials}\n[gossip]\naddr = \"{address}\"\nbootstrap = [{}]\n",
            peers.join(", ")
        )
    }

    fn steady(now_ms: i64) -> Observation {
        let current = config("creds", &["10.0.0.2:8787"], "10.0.0.1:8787");
        Observation {
            now_ms,
            agent: running(),
            config_on_disk: Some(current.clone()),
            running_config: Some(current.clone()),
            desired_config: current,
            credentials: "creds".into(),
            members: Some(2),
            reachable_peers: 2,
            self_revoked: false,
            runs_agent: true,
        }
    }

    #[test]
    fn an_idle_pass_changes_nothing() {
        let mut memory = Memory::default();
        let settings = Settings::default();
        for t in 0..10 {
            assert_eq!(decide(&steady(t * 15_000), &mut memory, &settings), vec![]);
        }
    }

    #[test]
    fn bootstrap_change_with_live_members_writes_without_restart() {
        let mut memory = Memory::default();
        let mut obs = steady(1_000);
        obs.desired_config = config("creds", &["10.0.0.3:8787"], "10.0.0.1:8787");
        assert_eq!(
            decide(&obs, &mut memory, &Settings::default()),
            vec![Action::WriteConfig]
        );
    }

    #[test]
    fn other_configuration_changes_restart_at_most_once_per_interval() {
        let settings = Settings::default();
        let mut memory = Memory::default();
        let mut obs = steady(0);
        obs.desired_config = config("creds", &["10.0.0.2:8787"], "10.0.0.9:8787");
        assert_eq!(
            decide(&obs, &mut memory, &settings),
            vec![Action::WriteConfig, Action::Restart(Cause::Configuration)]
        );
        // The restart has not taken effect yet (or failed): no second restart inside the
        // interval, only the write.
        obs.now_ms = 60_000;
        assert_eq!(
            decide(&obs, &mut memory, &settings),
            vec![Action::WriteConfig]
        );
        obs.now_ms = 120_000;
        assert_eq!(
            decide(&obs, &mut memory, &settings),
            vec![Action::WriteConfig, Action::Restart(Cause::Configuration)]
        );
    }

    #[test]
    fn isolation_restarts_once_then_rejoins_then_backs_off() {
        let settings = Settings::default();
        let mut memory = Memory::default();
        let mut obs = steady(0);
        obs.members = Some(0);
        // Isolated, but not for long enough.
        assert_eq!(decide(&obs, &mut memory, &settings), vec![]);
        obs.now_ms = 59_999;
        assert_eq!(decide(&obs, &mut memory, &settings), vec![]);
        obs.now_ms = 60_000;
        assert_eq!(
            decide(&obs, &mut memory, &settings),
            vec![Action::Restart(Cause::Isolation)]
        );
        // Still isolated after the restart: a rejoin, once the isolation window passed again.
        obs.now_ms = 90_000;
        assert_eq!(decide(&obs, &mut memory, &settings), vec![]);
        obs.now_ms = 120_000;
        assert_eq!(decide(&obs, &mut memory, &settings), vec![Action::Rejoin]);
        // Then backoff: no rejoin before twice the window.
        obs.now_ms = 179_999;
        assert_eq!(decide(&obs, &mut memory, &settings), vec![]);
        obs.now_ms = 240_000;
        assert_eq!(decide(&obs, &mut memory, &settings), vec![Action::Rejoin]);
        // Members came back: everything resets.
        obs.members = Some(1);
        obs.now_ms = 250_000;
        assert_eq!(decide(&obs, &mut memory, &settings), vec![]);
        assert_eq!(memory.isolated_since_ms, None);
    }

    #[test]
    fn a_lone_node_or_a_failed_inspection_never_restarts() {
        let settings = Settings::default();
        // Each scenario keeps its own memory, as a node would.
        let (mut alone_memory, mut blind_memory) = (Memory::default(), Memory::default());
        let mut alone = steady(0);
        alone.members = Some(0);
        alone.reachable_peers = 0;
        let mut blind = steady(0);
        blind.members = None;
        for t in 0..20 {
            alone.now_ms = t * 60_000;
            blind.now_ms = t * 60_000;
            assert_eq!(decide(&alone, &mut alone_memory, &settings), vec![]);
            assert_eq!(decide(&blind, &mut blind_memory, &settings), vec![]);
        }
    }

    #[test]
    fn new_credentials_restart_once() {
        let settings = Settings::default();
        let mut memory = Memory::default();
        let mut obs = steady(0);
        let renewed = config("renewed", &["10.0.0.2:8787"], "10.0.0.1:8787");
        obs.credentials = "renewed".into();
        obs.desired_config = renewed.clone();
        assert_eq!(
            decide(&obs, &mut memory, &settings),
            vec![Action::WriteConfig, Action::Restart(Cause::Credentials)]
        );
        // The agent restarted with the new credentials: nothing more to do.
        obs.config_on_disk = Some(renewed.clone());
        obs.running_config = Some(renewed);
        obs.now_ms = 1_000;
        assert_eq!(decide(&obs, &mut memory, &settings), vec![]);
    }

    #[test]
    fn crashes_restart_with_exponential_backoff_that_resets_when_stable() {
        let settings = Settings::default();
        let mut memory = Memory::default();
        let mut obs = steady(0);
        obs.agent = AgentStatus::Exited { code: Some(1) };
        assert_eq!(decide(&obs, &mut memory, &settings), vec![Action::Start]);
        // It crashed again at once: wait 2 s, then 4 s…
        obs.now_ms = 1_000;
        assert_eq!(decide(&obs, &mut memory, &settings), vec![]);
        obs.now_ms = 2_000;
        assert_eq!(decide(&obs, &mut memory, &settings), vec![Action::Start]);
        obs.now_ms = 5_000;
        assert_eq!(decide(&obs, &mut memory, &settings), vec![]);
        obs.now_ms = 6_000;
        assert_eq!(decide(&obs, &mut memory, &settings), vec![Action::Start]);
        assert_eq!(memory.crash_backoff_ms, 8_000);
        // Never beyond five minutes.
        for _ in 0..20 {
            obs.now_ms += CRASH_BACKOFF_MAX_MS;
            decide(&obs, &mut memory, &settings);
        }
        assert_eq!(memory.crash_backoff_ms, CRASH_BACKOFF_MAX_MS);
        // A minute of stable running resets it.
        let mut ok = steady(obs.now_ms + 10);
        decide(&ok, &mut memory, &settings);
        ok.now_ms += STABLE_AFTER_MS;
        decide(&ok, &mut memory, &settings);
        assert_eq!(memory.crash_backoff_ms, CRASH_BACKOFF_START_MS);
    }

    #[test]
    fn a_rate_limited_credentials_restart_happens_later_instead_of_being_lost() {
        let settings = Settings::default();
        let mut memory = Memory::default();
        // The first renewal restarts the agent.
        let mut obs = steady(0);
        let second = config("second", &["10.0.0.2:8787"], "10.0.0.1:8787");
        obs.credentials = "second".into();
        obs.desired_config = second.clone();
        assert_eq!(
            decide(&obs, &mut memory, &settings),
            vec![Action::WriteConfig, Action::Restart(Cause::Credentials)]
        );
        obs.config_on_disk = Some(second.clone());
        obs.running_config = Some(second);
        // A revocation list arrives 30 s later: written now, restart suppressed by the limit…
        let third = config("third", &["10.0.0.2:8787"], "10.0.0.1:8787");
        obs.now_ms = 30_000;
        obs.credentials = "third".into();
        obs.desired_config = third.clone();
        assert_eq!(
            decide(&obs, &mut memory, &settings),
            vec![Action::WriteConfig]
        );
        // …the file on disk now has the new credentials, but the agent still runs the old ones:
        obs.config_on_disk = Some(third);
        obs.now_ms = 60_000;
        assert_eq!(decide(&obs, &mut memory, &settings), vec![]);
        // …so the restart happens once the interval allows.
        obs.now_ms = 120_000;
        assert_eq!(
            decide(&obs, &mut memory, &settings),
            vec![Action::Restart(Cause::Credentials)]
        );
    }

    #[test]
    fn failed_starts_back_off_before_trying_a_configuration_again() {
        let settings = Settings::default();
        let mut memory = Memory::default();
        let mut obs = steady(0);
        obs.agent = AgentStatus::Stopped;
        obs.running_config = None;
        assert_eq!(decide(&obs, &mut memory, &settings), vec![Action::Start]);
        memory.start_failed(0);
        // Waits 1 s, then 2 s, then 4 s…
        obs.now_ms = 500;
        assert_eq!(decide(&obs, &mut memory, &settings), vec![]);
        obs.now_ms = 1_000;
        assert_eq!(decide(&obs, &mut memory, &settings), vec![Action::Start]);
        memory.start_failed(1_000);
        obs.now_ms = 2_999;
        assert_eq!(decide(&obs, &mut memory, &settings), vec![]);
        // While waiting with the last good configuration running, the failed one is neither
        // written again nor restarted into.
        let mut running_last_good = steady(3_000);
        running_last_good.desired_config = config("creds", &["10.0.0.2:8787"], "10.0.0.9:8787");
        running_last_good.now_ms = 2_000;
        assert_eq!(decide(&running_last_good, &mut memory, &settings), vec![]);
        // Never longer than five minutes; a success resets it.
        for i in 0..30 {
            memory.start_failed(i);
        }
        assert_eq!(memory.config_retry_at_ms, Some(29 + CRASH_BACKOFF_MAX_MS));
        memory.start_succeeded();
        assert_eq!(memory.config_retry_at_ms, None);
    }

    #[test]
    fn api_and_worker_members_never_run_an_agent() {
        let settings = Settings::default();
        let mut memory = Memory::default();
        let mut obs = steady(0);
        obs.runs_agent = false;
        // One left running (adopted) is stopped; none is ever started or configured.
        assert_eq!(decide(&obs, &mut memory, &settings), vec![Action::Stop]);
        obs.agent = AgentStatus::Stopped;
        obs.config_on_disk = None;
        obs.running_config = None;
        assert_eq!(decide(&obs, &mut memory, &settings), vec![]);
        obs.agent = AgentStatus::Exited { code: Some(1) };
        assert_eq!(decide(&obs, &mut memory, &settings), vec![]);
    }

    #[test]
    fn self_revocation_stops_the_agent_and_never_starts_it() {
        let settings = Settings::default();
        let mut memory = Memory::default();
        let mut obs = steady(0);
        obs.self_revoked = true;
        assert_eq!(decide(&obs, &mut memory, &settings), vec![Action::Stop]);
        obs.agent = AgentStatus::Stopped;
        assert_eq!(decide(&obs, &mut memory, &settings), vec![]);
        obs.agent = AgentStatus::Exited { code: None };
        assert_eq!(decide(&obs, &mut memory, &settings), vec![]);
    }

    #[test]
    fn a_stopped_agent_is_started_with_the_desired_configuration() {
        let mut memory = Memory::default();
        let mut obs = steady(0);
        obs.agent = AgentStatus::Stopped;
        obs.config_on_disk = None;
        obs.running_config = None;
        assert_eq!(
            decide(&obs, &mut memory, &Settings::default()),
            vec![Action::WriteConfig, Action::Start]
        );
    }
}
