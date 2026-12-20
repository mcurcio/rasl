// The change events of the config's reload (the system page's `ChangeEvent`, which Python's
// server does not have): `changeEvents`, STATUS first, then each step of every change as it
// happens. An adapter only: it maps what `rasl_config::reload` publishes ([`Changes`]) and
// keeps no state of its own; STATUS again after falling more than `EVENT_BACKLOG` events
// behind is the publisher's rule, not this file's.

use std::sync::Arc;

use async_graphql::{Context, SimpleObject, Subscription, Union};
use futures_util::Stream;
use rasl_config::reload::{
    ChangeEvent as Event, ReloadProblem as Problem, Status, UpdateSummary as Summary,
};

use super::editor::{problem, ConfigProblem};
use super::schema::state;

/// One step of a change to the config's files, as every subscriber sees it.
#[derive(Union)]
pub(crate) enum ChangeEvent {
    Status(StatusEvent),
    Saved(SavedEvent),
    Reloaded(ReloadedEvent),
    ReloadFailed(ReloadFailedEvent),
    Superseded(SupersededEvent),
    NeedsRestart(NeedsRestartEvent),
    Settled(SettledEvent),
}

/// The whole current picture: first on every subscription, again after a subscriber fell
/// behind, and when the root file becomes unreadable.
#[derive(SimpleObject)]
pub(crate) struct StatusEvent {
    /// The files version last loaded; null when the root file cannot be read.
    files: Option<String>,
    /// The files version the show runs.
    running: String,
    /// Whether the show has finished easing into `running`.
    settled: bool,
    /// Why the last reload failed; null when it succeeded or none was tried.
    last_failure: Option<ReloadProblem>,
    /// The settings changed since rasl started that apply only when it starts again
    /// (`changed <block> <setting>`).
    restart_changes: Vec<String>,
}

/// New files were loaded (also when they do not build).
#[derive(SimpleObject)]
pub(crate) struct SavedEvent {
    files: String,
}

/// What an update changed, as the runtime applied it.
#[derive(SimpleObject)]
pub(crate) struct UpdateSummary {
    added: Vec<String>,
    removed: Vec<String>,
    restarted: Vec<String>,
    updated_in_place: Vec<String>,
    rerouted: Vec<String>,
    /// The update's transition, in seconds.
    fade_seconds: f64,
}

/// The show now runs `running` (also when nothing in the graph changed).
#[derive(SimpleObject)]
pub(crate) struct ReloadedEvent {
    running: String,
    update: UpdateSummary,
}

/// The files did not build, or the runtime refused the update; the show runs `running`.
#[derive(SimpleObject)]
pub(crate) struct ReloadFailedEvent {
    /// The files that failed; null when the root file could not be read.
    files: Option<String>,
    running: String,
    problem: ReloadProblem,
}

/// A version a newer one replaced before it was applied: it never runs.
#[derive(SimpleObject)]
pub(crate) struct SupersededEvent {
    files: String,
}

/// The settings that apply only when rasl starts again changed (empty again after a revert).
#[derive(SimpleObject)]
pub(crate) struct NeedsRestartEvent {
    files: String,
    changes: Vec<String>,
}

/// Every ease the updates started has ended: the lights show `running` at rest.
#[derive(SimpleObject)]
pub(crate) struct SettledEvent {
    running: String,
}

/// Why a reload changed nothing.
#[derive(Union)]
pub(crate) enum ReloadProblem {
    /// A problem in the files, placed where it is written.
    Config(Box<ConfigProblem>),
    Unreadable(UnreadableProblem),
    Refused(RefusedProblem),
    RuntimeStopped(RuntimeStoppedProblem),
}

/// The root file could not be read.
#[derive(SimpleObject)]
pub(crate) struct UnreadableProblem {
    message: String,
}

/// The runtime refused the update.
#[derive(SimpleObject)]
pub(crate) struct RefusedProblem {
    message: String,
}

/// The run ended before the update was applied.
#[derive(SimpleObject)]
pub(crate) struct RuntimeStoppedProblem {
    message: String,
}

fn reload_problem(p: &Problem) -> ReloadProblem {
    let message = p.to_string();
    match p {
        Problem::Config(error) => ReloadProblem::Config(Box::new(problem(error))),
        Problem::Unreadable(_) => ReloadProblem::Unreadable(UnreadableProblem { message }),
        Problem::Refused(_) => ReloadProblem::Refused(RefusedProblem { message }),
        Problem::RuntimeStopped => ReloadProblem::RuntimeStopped(RuntimeStoppedProblem { message }),
    }
}

fn names(list: &[Arc<str>]) -> Vec<String> {
    list.iter().map(ToString::to_string).collect()
}

fn status(status: &Status) -> StatusEvent {
    StatusEvent {
        files: status.files.as_ref().map(ToString::to_string),
        running: status.running.to_string(),
        settled: status.settled,
        last_failure: status
            .last_reload
            .as_ref()
            .and_then(|end| end.problem.as_deref())
            .map(reload_problem),
        restart_changes: status.restart_changes.clone(),
    }
}

/// `event` as the schema gives it.
pub(crate) fn change_event(event: &Event) -> ChangeEvent {
    match event {
        Event::Status(s) => ChangeEvent::Status(status(s)),
        Event::Saved { files } => ChangeEvent::Saved(SavedEvent {
            files: files.to_string(),
        }),
        Event::Reloaded {
            running, update, ..
        } => ChangeEvent::Reloaded(ReloadedEvent {
            running: running.to_string(),
            update: summary(update),
        }),
        Event::ReloadFailed {
            files,
            running,
            problem,
        } => ChangeEvent::ReloadFailed(ReloadFailedEvent {
            files: files.as_ref().map(ToString::to_string),
            running: running.to_string(),
            problem: reload_problem(problem),
        }),
        Event::Superseded { files } => ChangeEvent::Superseded(SupersededEvent {
            files: files.to_string(),
        }),
        Event::NeedsRestart { files, changes } => ChangeEvent::NeedsRestart(NeedsRestartEvent {
            files: files.to_string(),
            changes: changes.to_vec(),
        }),
        Event::Settled { running } => ChangeEvent::Settled(SettledEvent {
            running: running.to_string(),
        }),
    }
}

fn summary(s: &Summary) -> UpdateSummary {
    UpdateSummary {
        added: names(&s.added),
        removed: names(&s.removed),
        restarted: names(&s.restarted),
        updated_in_place: names(&s.updated_in_place),
        rerouted: names(&s.rerouted),
        fade_seconds: s.fade_seconds,
    }
}

#[derive(Default)]
pub(crate) struct ChangesSubscription;

#[Subscription]
impl ChangesSubscription {
    /// STATUS first, then each step of every change to the config's files as it happens;
    /// STATUS again after falling more than 64 events behind (the events lost meanwhile are
    /// not sent). Nothing when the config is not watched (`--no-watch`).
    async fn change_events(&self, ctx: &Context<'_>) -> impl Stream<Item = ChangeEvent> {
        let stream = state(ctx).changes().subscribe();
        futures_util::stream::unfold(stream, |mut stream| async move {
            let event = stream.next().await?;
            Some((change_event(&event), stream))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rasl_config::reload::ReloadEnd;
    use rasl_config::{FilesVersion, Load};

    fn version(text: &str) -> FilesVersion {
        match Load::of_texts(&[("c.conf", text)], "c.conf") {
            Load::Loaded { version, .. } => version,
            Load::Unreadable { error, .. } => panic!("{error}"),
        }
    }

    #[test]
    fn status_names_the_last_failure_only_while_it_is_the_last_reload() {
        let mut s = Status {
            watching: None,
            files: None,
            running: version("a"),
            last_reload: Some(ReloadEnd {
                at: std::time::SystemTime::now(),
                problem: Some(Arc::new(Problem::RuntimeStopped)),
            }),
            restart_changes: vec!["changed ui port".into()],
            graph: Arc::default(),
            settled: false,
        };
        let event = status(&s);
        assert_eq!(event.files, None);
        assert_eq!(event.running, version("a").to_string());
        assert!(matches!(
            event.last_failure,
            Some(ReloadProblem::RuntimeStopped(RuntimeStoppedProblem { ref message })) if message == "the runtime stopped"
        ));
        assert_eq!(event.restart_changes, ["changed ui port"]);
        s.last_reload = Some(ReloadEnd {
            at: std::time::SystemTime::now(),
            problem: None,
        });
        assert!(status(&s).last_failure.is_none());
    }
}
