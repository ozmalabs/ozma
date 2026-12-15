// SPDX-License-Identifier: AGPL-3.0-only
//! Route templates, precedence and conflicts.
//!
//! [`RouteMatcher`] holds every route rule, so a later revision can replace
//! [`TemplateMatcher`] without touching the host. Revision 2 (A4.2):
//!
//! * a template is `/`-separated static segments, `{name}` (one non-empty
//!   raw segment) and an optional final `{name:path}` tail (one or more
//!   non-empty raw segments); it matches the raw path exactly;
//! * among matching routes that list the method, precedence decides: at the
//!   first differing segment, static beats parameter beats tail;
//! * two routes conflict when their templates have the same shape (equal
//!   after dropping parameter names) and share a method; a core tail also
//!   reserves its whole subtree for its methods.

use std::collections::BTreeMap;

use crate::manifest::{Method, RouteKind, ALL_METHODS};

/// One template segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment<'a> {
    Static(&'a str),
    Param(&'a str),
    Tail(&'a str),
}

/// Parse a template (already syntax-checked by [`crate::naming`]). A
/// trailing slash (and the root `/`) is a final empty static segment.
pub fn template(path: &str) -> Vec<Segment<'_>> {
    path.split('/')
        .skip(1)
        .map(|seg| {
            if let Some(inner) = seg.strip_prefix('{').and_then(|r| r.strip_suffix('}')) {
                match inner.strip_suffix(":path") {
                    Some(name) => Segment::Tail(name),
                    None => Segment::Param(inner),
                }
            } else {
                Segment::Static(seg)
            }
        })
        .collect()
}

/// Raw parameter values of a matched path.
pub type Params = BTreeMap<String, String>;

/// A route as the matcher sees it: a template and its methods (`None`
/// means every method, used by core reserved routes).
#[derive(Debug, Clone, Copy)]
pub struct RouteShape<'a> {
    pub path: &'a str,
    pub methods: Option<&'a [Method]>,
    /// `None` for a core reserved route, which reserves both kinds.
    pub kind: Option<RouteKind>,
}

impl<'a> RouteShape<'a> {
    /// A shape of either kind (core reserved routes, tests).
    pub fn any(path: &'a str, methods: Option<&'a [Method]>) -> Self {
        Self { path, methods, kind: None }
    }

    fn same_kind(&self, other: &RouteShape<'_>) -> bool {
        match (self.kind, other.kind) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        }
    }

    fn has(&self, m: Method) -> bool {
        self.methods.is_none_or(|ms| ms.contains(&m))
    }

    fn shares_method(&self, other: &RouteShape<'_>) -> bool {
        ALL_METHODS.iter().any(|m| self.has(*m) && other.has(*m))
    }
}

/// The rules the host uses to match, rank and check routes.
pub trait RouteMatcher: Send + Sync {
    /// Parameters of the raw `path` (query removed) under `template`, or
    /// `None` when it does not match.
    fn matches(&self, template: &str, path: &str) -> Option<Params>;
    /// Precedence key; the highest wins among matching routes.
    fn precedence(&self, template: &str) -> Vec<u8>;
    /// Whether two routes of capabilities (the same or different) conflict.
    fn conflict(&self, a: RouteShape<'_>, b: RouteShape<'_>) -> bool;
    /// Whether a capability route conflicts with a core reserved route.
    fn core_conflict(&self, core: RouteShape<'_>, route: RouteShape<'_>) -> bool;
}

/// Revision 2 path templates.
#[derive(Debug, Clone, Copy, Default)]
pub struct TemplateMatcher;

fn shape(path: &str) -> Vec<Option<&str>> {
    // Static text kept, parameters erased; tails marked distinctly.
    template(path)
        .into_iter()
        .map(|s| match s {
            Segment::Static(t) => Some(t),
            Segment::Param(_) => None,
            Segment::Tail(_) => Some("{:path}"),
        })
        .collect()
}

/// Whether two templates have the same shape (equal after dropping
/// parameter names).
pub fn same_shape(a: &str, b: &str) -> bool {
    shape(a) == shape(b)
}

/// `(ends in a trailing slash, segments without it)`.
fn split_slash<'a>(mut t: Vec<Segment<'a>>) -> (bool, Vec<Segment<'a>>) {
    if t.last() == Some(&Segment::Static("")) {
        t.pop();
        (true, t)
    } else {
        (false, t)
    }
}

fn overlap(a: &[Segment<'_>], b: &[Segment<'_>]) -> bool {
    match (a.first(), b.first()) {
        (Some(Segment::Tail(_)), _) => !b.is_empty(),
        (_, Some(Segment::Tail(_))) => !a.is_empty(),
        (None, None) => true,
        (None, _) | (_, None) => false,
        (Some(Segment::Static(x)), Some(Segment::Static(y))) if x != y => false,
        _ => overlap(&a[1..], &b[1..]),
    }
}

/// Whether some concrete path matches both templates, ignoring precedence.
pub fn overlaps(a: &str, b: &str) -> bool {
    let (sa, ta) = split_slash(template(a));
    let (sb, tb) = split_slash(template(b));
    sa == sb && overlap(&ta, &tb)
}

impl RouteMatcher for TemplateMatcher {
    fn matches(&self, template_path: &str, path: &str) -> Option<Params> {
        let path = path.split('?').next().unwrap_or("");
        let mut have: Vec<&str> = path.split('/').skip(1).collect();
        // A template ending in `/` (the root included) matches only a raw
        // path ending in `/`, and one without only a path without.
        let (want_slash, want) = split_slash(template(template_path));
        let have_slash = have.last() == Some(&"");
        if want_slash != have_slash {
            return None;
        }
        if have_slash {
            have.pop();
        }
        let mut params = Params::new();
        for (i, seg) in want.iter().enumerate() {
            match seg {
                Segment::Tail(name) => {
                    let rest = have.get(i..).unwrap_or(&[]);
                    if rest.is_empty() || rest.iter().any(|s| s.is_empty()) {
                        return None;
                    }
                    params.insert((*name).to_string(), rest.join("/"));
                    return Some(params);
                }
                Segment::Static(text) => {
                    if have.get(i) != Some(text) {
                        return None;
                    }
                }
                Segment::Param(name) => {
                    let value = have.get(i).filter(|v| !v.is_empty())?;
                    params.insert((*name).to_string(), (*value).to_string());
                }
            }
        }
        (have.len() == want.len()).then_some(params)
    }

    fn precedence(&self, template_path: &str) -> Vec<u8> {
        template(template_path)
            .iter()
            .map(|s| match s {
                Segment::Static(_) => 2,
                Segment::Param(_) => 1,
                Segment::Tail(_) => 0,
            })
            .collect()
    }

    fn conflict(&self, a: RouteShape<'_>, b: RouteShape<'_>) -> bool {
        // ABI 1.1: an http and a websocket route may share a template.
        shape(a.path) == shape(b.path) && a.shares_method(&b) && a.same_kind(&b)
    }

    fn core_conflict(&self, core: RouteShape<'_>, route: RouteShape<'_>) -> bool {
        if !core.shares_method(&route) {
            return false;
        }
        if matches!(template(core.path).last(), Some(Segment::Tail(_))) {
            // A core tail reserves its subtree, trailing slashes included.
            return overlaps(core.path, route.path) || overlaps(&format!("{}/", core.path), route.path);
        }
        shape(core.path) == shape(route.path)
    }
}

/// Result of resolving a request against a route table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution<O> {
    /// The owner and the raw parameter values.
    Route(O, Params),
    /// A template matches the path but no route for that method (405).
    MethodNotAllowed,
    /// No template matches (404).
    NotFound,
}

/// Resolve `method path` among candidates `(owner, shape)`. The highest
/// precedence among matching routes that list the method wins.
pub fn resolve<'a, O: Clone>(
    matcher: &dyn RouteMatcher,
    candidates: impl IntoIterator<Item = (O, RouteShape<'a>)>,
    method: Method,
    path: &str,
) -> Resolution<O> {
    resolve_request(matcher, candidates, method, path, false)
}

/// [`resolve`] for a request that is (`upgrade`) or is not a WebSocket
/// upgrade. ABI 1.1: when an `http` and a `websocket` route share the
/// winning template, an upgrade takes the `websocket` route and any other
/// request the `http` route; a template with one kind of route takes the
/// request either way.
pub fn resolve_request<'a, O: Clone>(
    matcher: &dyn RouteMatcher,
    candidates: impl IntoIterator<Item = (O, RouteShape<'a>)>,
    method: Method,
    path: &str,
    upgrade: bool,
) -> Resolution<O> {
    let want = if upgrade { RouteKind::Websocket } else { RouteKind::Http };
    let fits = |k: Option<RouteKind>| k.unwrap_or(want) == want;
    let mut best: Option<(O, Params, Vec<u8>, bool)> = None;
    let mut seen = false;
    for (owner, route) in candidates {
        let Some(params) = matcher.matches(route.path, path) else {
            continue;
        };
        seen = true;
        if !route.has(method) {
            continue;
        }
        let rank = matcher.precedence(route.path);
        let fit = fits(route.kind);
        let better = match &best {
            None => true,
            Some((_, _, r, f)) => rank > *r || (rank == *r && fit && !*f),
        };
        if better {
            best = Some((owner, params, rank, fit));
        }
    }
    match best {
        Some((owner, params, _, _)) => Resolution::Route(owner, params),
        None if seen => Resolution::MethodNotAllowed,
        None => Resolution::NotFound,
    }
}

/// How the edge serves a request with implicit `HEAD` (revision 4): the
/// owner, and the method it forwards. A `HEAD` request goes to a route that
/// lists `HEAD`; otherwise an `http` route that lists `GET` serves it as
/// `GET` (the edge drops the body). In precedence a `GET` route counts as
/// listing `HEAD`; among the routes of the winning template one that lists
/// `HEAD` wins. WebSocket routes never serve `HEAD`.
pub fn resolve_head<'a, O: Clone>(
    matcher: &dyn RouteMatcher,
    candidates: impl IntoIterator<Item = (O, RouteShape<'a>)>,
    method: Method,
    path: &str,
) -> Resolution<(O, Method)> {
    let candidates: Vec<(O, RouteShape<'a>)> = candidates.into_iter().collect();
    if method != Method::Head {
        return match resolve(matcher, candidates, method, path) {
            Resolution::Route(o, p) => Resolution::Route((o, method), p),
            Resolution::MethodNotAllowed => Resolution::MethodNotAllowed,
            Resolution::NotFound => Resolution::NotFound,
        };
    }
    let mut seen = false;
    let mut best: Option<(O, Params, Vec<u8>, bool)> = None;
    for (owner, route) in candidates {
        let Some(params) = matcher.matches(route.path, path) else { continue };
        seen = true;
        let head = route.has(Method::Head);
        let get = route.has(Method::Get) && route.kind.unwrap_or(RouteKind::Http) == RouteKind::Http;
        if !head && !get {
            continue;
        }
        let rank = matcher.precedence(route.path);
        let better = match &best {
            None => true,
            Some((_, _, r, h)) => rank > *r || (rank == *r && head && !*h),
        };
        if better {
            best = Some((owner, params, rank, head));
        }
    }
    match best {
        Some((o, p, _, head)) => Resolution::Route((o, if head { Method::Head } else { Method::Get }), p),
        None if seen => Resolution::MethodNotAllowed,
        None => Resolution::NotFound,
    }
}

/// The methods the routes matching `path` serve, implicit `HEAD` included
/// and `OPTIONS` left out (a CORS preflight's allowed methods), in schema
/// order; `None` when no template matches.
pub fn methods_at<'a>(matcher: &dyn RouteMatcher, routes: impl IntoIterator<Item = RouteShape<'a>>, path: &str) -> Option<Vec<Method>> {
    let mut found = false;
    let mut methods = std::collections::BTreeSet::new();
    for r in routes {
        if matcher.matches(r.path, path).is_none() {
            continue;
        }
        found = true;
        for m in ALL_METHODS {
            if r.has(m) {
                methods.insert(m);
            }
        }
        if r.has(Method::Get) && r.kind.unwrap_or(RouteKind::Http) == RouteKind::Http {
            methods.insert(Method::Head);
        }
    }
    methods.remove(&Method::Options);
    found.then(|| ALL_METHODS.iter().copied().filter(|m| methods.contains(m)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_rules() {
        let m = TemplateMatcher;
        assert!(m.matches("/api/v1/audio", "/api/v1/audio/volume").is_none());
        assert!(m.matches("/api/v1/audio", "/api/v1/audio/").is_none());
        assert_eq!(
            m.matches("/api/v1/media/items/{item}", "/api/v1/media/items/a%2Fb")
                .unwrap()["item"],
            "a%2Fb"
        );
        assert_eq!(
            m.matches("/f/{p:path}", "/f/a/b/c").unwrap()["p"],
            "a/b/c"
        );
        assert!(m.matches("/f/{p:path}", "/f/a//b").is_none());
        assert!(m.precedence("/a/me") > m.precedence("/a/{id}"));
        assert!(m.precedence("/a/{id}") > m.precedence("/a/{p:path}"));
        assert!(overlaps("/api/v1/auth/{r:path}", "/api/v1/auth/oidc"));
        // ABI 1.1 root and trailing-slash templates.
        assert!(m.matches("/", "/").is_some());
        assert!(m.matches("/", "/x").is_none());
        assert!(m.matches("/a/", "/a/").is_some());
        assert!(m.matches("/a/", "/a").is_none());
        assert!(m.matches("/a", "/a/").is_none());
        assert_eq!(m.matches("/p/{r:path}/", "/p/a/b/").unwrap()["r"], "a/b");
        assert!(m.matches("/p/{r:path}/", "/p/").is_none());
        assert!(m.matches("/p/{r:path}/", "/p/a//b/").is_none());
        assert!(m.matches("/p/{r:path}", "/p/a/").is_none());
        assert!(m.matches("/a/{x}", "/a//").is_none());
    }
}
