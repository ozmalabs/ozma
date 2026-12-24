use crate::error::{err, Result};
use crate::model::{parse_events, parse_history, Snapshot};
use crate::package::{
    RequestParams, SitePackage, OP_EVENTS_POLL, OP_HISTORY_OLDER, OP_HISTORY_OPEN,
};
use crate::state::Session;
use crate::transport::{Fetcher, RequestTarget};

fn finish(session: &mut Session) -> Result<Vec<Snapshot>> {
    let cached_a = session
        .cached("a")
        .ok_or_else(|| err("channel a was not retained in the bounded cache"))?;
    Ok(vec![cached_a])
}

/// Hand-written operation sequence: literal endpoints, query strings and
/// direct typed response decoding.
pub fn run_native(fetcher: &mut dyn Fetcher) -> Result<Vec<Snapshot>> {
    let mut session = Session::default();

    let target = RequestTarget::new("/history", vec![("channel", "a")]);
    let first = parse_history(fetcher.fetch(&target)?)?;
    let first_snapshot = session.open_history("a", None, first)?;

    let target = RequestTarget::new("/history", vec![("channel", "a"), ("cursor", "older")]);
    let older = parse_history(fetcher.fetch(&target)?)?;
    let older_snapshot = session.open_history("a", Some("older"), older)?;

    let after = session.current_seq("a")?;
    let after_text = after.to_string();
    let target = RequestTarget::new("/events", vec![("channel", "a"), ("after", &after_text)]);
    let events = parse_events(fetcher.fetch(&target)?)?;
    let events_snapshot = session.apply_events("a", after, events)?;

    let target = RequestTarget::new("/history", vec![("channel", "b")]);
    let second_channel = parse_history(fetcher.fetch(&target)?)?;
    let switch_snapshot = session.open_history("b", None, second_channel)?;

    let mut snapshots = vec![
        first_snapshot,
        older_snapshot,
        events_snapshot,
        switch_snapshot,
    ];
    snapshots.extend(finish(&mut session)?);
    Ok(snapshots)
}

/// Package-driven sequence: endpoints, query arguments, declared response
/// shapes and cache bounds all come from the validated site package.
pub fn run_package(package: &SitePackage, fetcher: &mut dyn Fetcher) -> Result<Vec<Snapshot>> {
    let mut session = Session::with_limits(package.limits())?;

    let target = package.target(
        OP_HISTORY_OPEN,
        RequestParams {
            channel: "a",
            cursor: None,
            after: None,
        },
    )?;
    let value = fetcher.fetch(&target)?;
    package.check_response(OP_HISTORY_OPEN, &value)?;
    let first = parse_history(value)?;
    let first_snapshot = session.open_history("a", None, first)?;

    let target = package.target(
        OP_HISTORY_OLDER,
        RequestParams {
            channel: "a",
            cursor: Some("older"),
            after: None,
        },
    )?;
    let value = fetcher.fetch(&target)?;
    package.check_response(OP_HISTORY_OLDER, &value)?;
    let older = parse_history(value)?;
    let older_snapshot = session.open_history("a", Some("older"), older)?;

    let after = session.current_seq("a")?;
    let target = package.target(
        OP_EVENTS_POLL,
        RequestParams {
            channel: "a",
            cursor: None,
            after: Some(after),
        },
    )?;
    let value = fetcher.fetch(&target)?;
    package.check_response(OP_EVENTS_POLL, &value)?;
    let events = parse_events(value)?;
    let events_snapshot = session.apply_events("a", after, events)?;

    let target = package.target(
        OP_HISTORY_OPEN,
        RequestParams {
            channel: "b",
            cursor: None,
            after: None,
        },
    )?;
    let value = fetcher.fetch(&target)?;
    package.check_response(OP_HISTORY_OPEN, &value)?;
    let second_channel = parse_history(value)?;
    let switch_snapshot = session.open_history("b", None, second_channel)?;

    let mut snapshots = vec![
        first_snapshot,
        older_snapshot,
        events_snapshot,
        switch_snapshot,
    ];
    snapshots.extend(finish(&mut session)?);
    Ok(snapshots)
}
