//! Dashboard deep links, so a client (or the student) can check any claim a tool makes.
//!
//! The page routes are the SvelteKit routes in `web/src/routes`: `/students/{id}` is a student's
//! dashboard and `?concept={cid}` selects one concept on it (`StudentDashboard.svelte` reads that
//! search parameter). The JSON routes are the dashboard API (`src/dashboard/mod.rs`). Ids are
//! validated to `[a-z0-9_-]` before a link is built, so nothing needs escaping.

use std::net::SocketAddr;

use serde_json::{Value as Json, json};

/// The dashboard's base URL, or nothing when the dashboard is not running (then tools omit links
/// rather than emit dead ones).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Links {
    base: String,
}

impl Links {
    /// Links to the dashboard listening on `addr` (`http://127.0.0.1:7878`, `http://[::1]:7878`).
    pub fn new(addr: SocketAddr) -> Self {
        Self {
            base: format!("http://{addr}"),
        }
    }

    /// Links under an external base URL (public mode: `https://keystone.nryn.dev`), no trailing
    /// slash.
    pub fn with_base(base: impl Into<String>) -> Self {
        Self {
            base: base.into().trim_end_matches('/').to_string(),
        }
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    /// The student's dashboard page.
    pub fn student_page(&self, student: &str) -> String {
        format!("{}/students/{student}", self.base)
    }

    /// The student's dashboard home URL: the `dashboard_url` every tool result carries at the top
    /// level, so the student can open their dashboard from any answer. The same page as
    /// [`Links::student_page`].
    pub fn dashboard_url(&self, student: &str) -> String {
        self.student_page(student)
    }

    /// The `Dashboard: …` line appended to a result's text content, so the link survives an
    /// assistant summarising the structured content.
    pub fn dashboard_line(&self, student: &str) -> String {
        format!("Dashboard: {}", self.dashboard_url(student))
    }

    /// The student's dashboard page with one concept selected.
    pub fn concept_page(&self, student: &str, concept: &str) -> String {
        format!("{}/students/{student}?concept={concept}", self.base)
    }

    /// The concept's JSON: the concept, its mastery history and its prerequisites and dependents.
    pub fn concept_api(&self, student: &str, concept: &str) -> String {
        format!("{}/api/students/{student}/concepts/{concept}", self.base)
    }

    /// The student's answer log, newest first (JSON).
    pub fn answers_api(&self, student: &str) -> String {
        format!("{}/api/students/{student}/answers", self.base)
    }

    /// `{"page", "api"}` for a concept.
    pub fn concept(&self, student: &str, concept: &str) -> Json {
        json!({
            "page": self.concept_page(student, concept),
            "api": self.concept_api(student, concept),
        })
    }

    /// `{"page", "answers"}` for a student.
    pub fn student(&self, student: &str) -> Json {
        json!({
            "page": self.student_page(student),
            "answers": self.answers_api(student),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dashboard_url_is_the_student_page_on_both_schemes() {
        let local = Links::new("127.0.0.1:7878".parse().unwrap());
        assert_eq!(
            local.dashboard_url("ann"),
            "http://127.0.0.1:7878/students/ann"
        );
        assert_eq!(local.dashboard_url("ann"), local.student_page("ann"));
        assert_eq!(
            local.dashboard_line("ann"),
            "Dashboard: http://127.0.0.1:7878/students/ann"
        );
        // Public mode keeps the https base as configured; local mode is never forced to https.
        let public = Links::with_base("https://keystone.nryn.dev/");
        assert_eq!(
            public.dashboard_url("gh-123"),
            "https://keystone.nryn.dev/students/gh-123"
        );
        assert_eq!(
            public.student("gh-123")["page"],
            "https://keystone.nryn.dev/students/gh-123"
        );
    }
}
