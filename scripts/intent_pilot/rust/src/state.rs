use std::collections::{BTreeMap, HashMap};

use crate::error::{err, Result};
use crate::model::{Event, EventsResponse, HistoryResponse, Row, Snapshot, TENANT};

pub const MAX_CHANNELS: usize = 8;
pub const MAX_ROWS_PER_CHANNEL: usize = 128;
pub const MAX_CACHE_BYTES: usize = 64 * 1024;
pub const MAX_EVENTS_PER_RESPONSE: usize = 256;
const VALID_CHANNELS: [&str; 2] = ["a", "b"];
const VALID_NEXT_CURSOR: &str = "older";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheLimits {
    pub max_channels: usize,
    pub max_rows: usize,
    pub max_cache_bytes: usize,
}

impl Default for CacheLimits {
    fn default() -> Self {
        Self {
            max_channels: MAX_CHANNELS,
            max_rows: MAX_ROWS_PER_CHANNEL,
            max_cache_bytes: MAX_CACHE_BYTES,
        }
    }
}

#[derive(Debug, Clone)]
struct ChannelState {
    tenant: String,
    seq: u64,
    rows: BTreeMap<u64, Row>,
    next: Option<String>,
}

impl ChannelState {
    fn snapshot(&self, channel: &str) -> Snapshot {
        Snapshot {
            tenant: self.tenant.clone(),
            channel: channel.to_owned(),
            seq: self.seq,
            rows: self.rows.values().cloned().collect(),
            next: self.next.clone(),
        }
    }

    fn approx_bytes(&self, channel: &str) -> usize {
        let mut total =
            self.tenant.len() + channel.len() + self.next.as_ref().map_or(0, String::len);
        for row in self.rows.values() {
            total += 24 + row.author.len() + row.text.len();
        }
        total
    }
}

#[derive(Debug, Default)]
pub struct Session {
    limits: CacheLimits,
    channels: HashMap<String, ChannelState>,
    /// Least-recently-used channel keys first.
    order: Vec<String>,
}

impl Session {
    pub fn with_limits(limits: CacheLimits) -> Result<Self> {
        if limits.max_channels == 0 || limits.max_rows == 0 || limits.max_cache_bytes == 0 {
            return Err(err("cache limits must be positive"));
        }
        if limits.max_channels > MAX_CHANNELS
            || limits.max_rows > MAX_ROWS_PER_CHANNEL
            || limits.max_cache_bytes > MAX_CACHE_BYTES
        {
            return Err(err("cache limits exceed host bounds"));
        }
        Ok(Self {
            limits,
            channels: HashMap::new(),
            order: Vec::new(),
        })
    }

    fn validate_channel(channel: &str) -> Result<()> {
        if !VALID_CHANNELS.contains(&channel) {
            return Err(err("channel is outside the session scope"));
        }
        Ok(())
    }

    fn validate_envelope(tenant: &str, channel: &str, expected_channel: &str) -> Result<()> {
        Self::validate_channel(expected_channel)?;
        if tenant != TENANT {
            return Err(err("response tenant does not match session tenant"));
        }
        if channel != expected_channel {
            return Err(err("response channel does not match requested channel"));
        }
        Ok(())
    }

    fn validate_rows(rows: &[Row]) -> Result<()> {
        for row in rows {
            row.validate()?;
        }
        Ok(())
    }

    pub fn current_seq(&self, channel: &str) -> Result<u64> {
        self.channels
            .get(channel)
            .map(|state| state.seq)
            .ok_or_else(|| err("channel is not cached in this session"))
    }

    fn touch(&mut self, channel: &str) {
        self.order.retain(|item| item != channel);
        self.order.push(channel.to_owned());
    }

    fn total_bytes(&self) -> usize {
        self.channels
            .iter()
            .map(|(channel, state)| state.approx_bytes(channel))
            .sum()
    }

    fn enforce_bounds(&mut self) -> Result<()> {
        while self.channels.len() > self.limits.max_channels
            || self.total_bytes() > self.limits.max_cache_bytes
        {
            if self.order.len() <= 1 {
                return Err(err("cached channel exceeds cache byte limit"));
            }
            let victim = self.order.remove(0);
            self.channels.remove(&victim);
        }
        Ok(())
    }

    fn store(&mut self, channel: &str, state: ChannelState) -> Result<()> {
        if state.rows.len() > self.limits.max_rows {
            return Err(err("channel row limit exceeded"));
        }
        if state.approx_bytes(channel) > self.limits.max_cache_bytes {
            return Err(err("channel byte limit exceeded"));
        }
        self.channels.insert(channel.to_owned(), state);
        self.touch(channel);
        self.enforce_bounds()
    }

    /// Open a channel's latest page, or append its older page when
    /// `cursor` is `Some("older")`. The response is validated before state
    /// changes are committed.
    pub fn open_history(
        &mut self,
        expected_channel: &str,
        cursor: Option<&str>,
        response: HistoryResponse,
    ) -> Result<Snapshot> {
        Self::validate_envelope(&response.tenant, &response.channel, expected_channel)?;
        Self::validate_rows(&response.rows)?;
        if response.rows.len() > self.limits.max_rows {
            return Err(err("history page exceeds row limit"));
        }
        if let Some(next) = &response.next {
            if next != VALID_NEXT_CURSOR {
                return Err(err("unknown history cursor"));
            }
        }
        let mut ids = BTreeMap::new();
        for row in &response.rows {
            if ids.insert(row.id, row).is_some() {
                return Err(err("duplicate row id in history page"));
            }
        }

        match cursor {
            None => {
                let state = ChannelState {
                    tenant: response.tenant,
                    seq: response.seq,
                    rows: ids.into_iter().map(|(id, row)| (id, row.clone())).collect(),
                    next: response.next,
                };
                if state.rows.len() > self.limits.max_rows {
                    return Err(err("channel row limit exceeded"));
                }
                if state.approx_bytes(expected_channel) > self.limits.max_cache_bytes {
                    return Err(err("channel byte limit exceeded"));
                }
                self.store(expected_channel, state.clone())?;
                Ok(state.snapshot(expected_channel))
            }
            Some(requested_cursor) => {
                if requested_cursor != VALID_NEXT_CURSOR {
                    return Err(err("unknown history cursor requested"));
                }
                if response.next.is_some() {
                    return Err(err("older history must terminate pagination"));
                }
                let existing = self
                    .channels
                    .get(expected_channel)
                    .ok_or_else(|| err("older page requested for an uncached channel"))?;
                if existing.next.as_deref() != Some(VALID_NEXT_CURSOR) {
                    return Err(err("duplicate or out-of-order history cursor"));
                }
                if existing.seq != response.seq {
                    return Err(err("history sequence changed across pages"));
                }
                for id in ids.keys() {
                    if existing.rows.contains_key(id) {
                        return Err(err("older page duplicates an existing row"));
                    }
                }
                let mut working = existing.clone();
                working
                    .rows
                    .extend(ids.into_iter().map(|(id, row)| (id, row.clone())));
                working.next = response.next;
                if working.rows.len() > self.limits.max_rows {
                    return Err(err("channel row limit exceeded"));
                }
                if working.approx_bytes(expected_channel) > self.limits.max_cache_bytes {
                    return Err(err("channel byte limit exceeded"));
                }
                let snapshot = working.snapshot(expected_channel);
                self.store(expected_channel, working)?;
                Ok(snapshot)
            }
        }
    }

    /// Apply a contiguous event batch atomically. Sequence gaps, duplicate
    /// ids and stale/skipped revisions reject the whole batch.
    pub fn apply_events(
        &mut self,
        expected_channel: &str,
        after: u64,
        response: EventsResponse,
    ) -> Result<Snapshot> {
        Self::validate_envelope(&response.tenant, &response.channel, expected_channel)?;
        if response.events.len() > MAX_EVENTS_PER_RESPONSE {
            return Err(err("event batch exceeds size limit"));
        }
        let existing = self
            .channels
            .get(expected_channel)
            .ok_or_else(|| err("events requested for an uncached channel"))?;
        if existing.seq != after {
            return Err(err("event cursor does not match cached sequence"));
        }

        let mut working = existing.clone();
        let mut expected_seq = after;
        for event in &response.events {
            let seq = event.seq();
            let next_seq = expected_seq
                .checked_add(1)
                .ok_or_else(|| err("event sequence overflow"))?;
            if seq != next_seq {
                return Err(err("event sequence gap or duplicate"));
            }
            match event {
                Event::Edit { row, .. } => {
                    row.validate()?;
                    let current = working
                        .rows
                        .get_mut(&row.id)
                        .ok_or_else(|| err("edit targets an unknown row"))?;
                    let expected_revision = current
                        .revision
                        .checked_add(1)
                        .ok_or_else(|| err("row revision overflow"))?;
                    if row.revision != expected_revision {
                        return Err(err("edit revision does not follow the cached revision"));
                    }
                    *current = row.clone();
                }
                Event::Delete { id, .. } => {
                    if *id == 0 {
                        return Err(err("delete id must be positive"));
                    }
                    if working.rows.remove(id).is_none() {
                        return Err(err("delete targets an unknown row"));
                    }
                }
                Event::Add { row, .. } => {
                    row.validate()?;
                    if row.revision != 1 {
                        return Err(err("added row must start at revision 1"));
                    }
                    if working.rows.contains_key(&row.id) {
                        return Err(err("add duplicates an existing row"));
                    }
                    working.rows.insert(row.id, row.clone());
                    if working.rows.len() > self.limits.max_rows {
                        return Err(err("channel row limit exceeded"));
                    }
                }
            }
            expected_seq = seq;
        }

        if working.approx_bytes(expected_channel) > self.limits.max_cache_bytes {
            return Err(err("channel byte limit exceeded"));
        }
        working.seq = expected_seq;
        let snapshot = working.snapshot(expected_channel);
        self.store(expected_channel, working)?;
        Ok(snapshot)
    }

    /// Return cached state without issuing a request.
    pub fn cached(&mut self, channel: &str) -> Option<Snapshot> {
        let snapshot = self
            .channels
            .get(channel)
            .map(|state| state.snapshot(channel))?;
        self.touch(channel);
        Some(snapshot)
    }

    pub fn cached_channels(&self) -> usize {
        self.channels.len()
    }
}
