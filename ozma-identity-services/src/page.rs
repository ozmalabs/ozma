// SPDX-License-Identifier: AGPL-3.0-only
//! `IdentityProvider.login_page` and `_safe_redirect`, byte-identical.
//!
//! The page text is the legacy f-string (`page_template.rs`, generated from
//! `controller/idp.py`); the three insertions are the escaped error, the
//! sanitised `redirect_to` (also in every social button) and the social
//! buttons in configuration order.

use crate::util::{html_escape, py_title};

include!("page_template.rs");

/// `_safe_redirect`: relative paths only (open-redirect protection).
pub fn safe_redirect(url: &str) -> String {
    if url.is_empty() || url.starts_with("//") || url.split('/').next().is_some_and(|s| s.contains(':')) || !url.starts_with('/') {
        return "/".into();
    }
    url.into()
}

/// The page for `error` and `redirect_to`, with buttons for `providers`
/// (social provider `type` values).
pub fn login_page(error: &str, redirect_to: &str, providers: &[String]) -> String {
    let redirect_to = safe_redirect(redirect_to);
    let safe_redirect = html_escape(&redirect_to, true);
    let error_html = if error.is_empty() { String::new() } else { format!("<div class=\"error\">{}</div>", html_escape(error, true)) };
    let mut social = String::new();
    for p in providers {
        let label = html_escape(&py_title(p), true);
        let t = html_escape(p, true);
        social.push_str(&format!(
            "<a href=\"/auth/login/{t}?redirect_to={safe_redirect}\" class=\"social-btn social-{t}\">Sign in with {label}</a>\n"
        ));
    }
    let social_html = if social.is_empty() { String::new() } else { format!("<div class=\"divider\">or</div>{social}") };
    let mut page = String::with_capacity(3200);
    page.push_str(HEAD);
    page.push_str(&error_html);
    page.push_str(MID);
    page.push_str(&safe_redirect);
    page.push_str(MID2);
    page.push_str(&social_html);
    page.push_str(TAIL);
    page
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirects() {
        for (i, o) in [("/x", "/x"), ("//e", "/"), ("https://e/", "/"), ("javascript:x", "/"), ("x", "/"), ("", "/"), ("/a:b", "/a:b")] {
            assert_eq!(safe_redirect(i), o, "{i}");
        }
    }
}
