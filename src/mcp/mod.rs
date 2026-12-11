//! The MCP server: Keystone's study tools for the chat the student already uses.
//!
//! * [`tools`]: the tools themselves, transport-free and student-agnostic ([`Tools`]).
//! * [`guide`]: the student guide text shared by the `help` tool, the `getting_started`
//!   block on an empty record, the MCP prompts, and the shared sentences in `INSTRUCTIONS`.
//! * [`StudyServer`]: an `rmcp` server handler exposing them for one student.
//! * [`stdio`]: `keystone serve --stdio`, the MCP server on stdin/stdout with the dashboard
//!   on loopback in the same process.
//! * [`http`]: MCP over streamable HTTP, one URL per student (`/students/{student}/mcp`), run by
//!   `keystone serve --http` (`crate::serve`); in public mode one URL (`/mcp`) for every
//!   signed-in student.
//! * [`auth`]: public mode's OAuth sign-in (Keystone as the authorization server, GitHub
//!   upstream) and the bearer check on `/mcp`.
//!
//! See `docs/mcp.md` for the process model, every tool's input and output, and the error codes.

pub mod auth;
pub mod error;
pub mod guide;
pub mod http;
pub mod links;
pub mod schema;
pub mod stdio;
pub mod sync;
pub mod tools;

use std::sync::Arc;

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::tool::ToolCallContext;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, GetPromptRequestParams,
    GetPromptResponse, GetPromptResult, Implementation, ListPromptsResult, PaginatedRequestParams,
    Prompt, PromptMessage, Role, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, tool, tool_handler, tool_router};

pub use error::ToolError;
pub use links::Links;
pub use sync::{EmbedderSource, SyncOptions, Syncer};
pub use tools::{Clock, Ids, ToolResult, Tools, wall_clock};

use tools::{
    AddConceptsInput, AddMaterialInput, AddQuestionsInput, AddSubjectInput, ConceptPairInput,
    GetQuestionInput, GradeFreeTextInput, HelpInput, ListInput, ListSubjectsInput,
    NextToStudyInput, ProgressInput, RecallInput, RemoveConceptInput, RestoreConceptInput,
    SubmitAnswerInput, WhyInput,
};

tokio::task_local! {
    static MCP_ACCOUNT_ADMISSION: Option<Arc<std::fs::File>>;
}

pub(crate) fn current_account_admission() -> Option<Arc<std::fs::File>> {
    MCP_ACCOUNT_ADMISSION.try_with(Clone::clone).ok().flatten()
}

/// What the server tells the client about itself (`initialize`'s `instructions`).
///
/// The student-experience sentences here (the daily rhythm, the shared call to action, the
/// dashboard-link rule) are also in [`guide`]; a drift test pins them across the surfaces,
/// so edit them there first and keep this text in step.
pub const INSTRUCTIONS: &str = "Keystone is the student's study record, organised as topics \
(concepts in the tools). Mastery has to be earned: only answers Keystone grades itself \
(mcq, numeric, short_exact) count toward mastery, spread over days. A little each day \
works best: mastering a topic takes correct answers that count on at least 3 different \
days, spread over time, so coming back tomorrow is part of the plan, not falling behind. \
Explain that rhythm once, early in a session, in plain words. Typical flow: add_material \
and add_concepts (with prerequisites) from what the student is studying, add_questions \
for each topic, then next_to_study to pick a topic, get_question to ask (never invent the \
answer key in chat), submit_answer with the student's answer exactly as given, and why / \
progress / at_risk / due_for_review to explain where they stand. Topics belong to a subject: \
when the student starts a new subject, pass its name as subject to add_concepts (list_subjects \
shows the subjects there are), and pass subject to next_to_study, due_for_review, at_risk, \
progress or recall when the student asks for one subject only. When the student says \
what they \
are stuck on (\"confused about rates\"), recall finds the matching topics and the weak \
earlier topics under them. free_text answers are graded by you with grade_free_text and \
never count toward mastery. Results also carry links (links.page) the student can open \
to check any claim. If the student asks how Keystone works, or a result carries a \
getting_started block because the record has no topics yet, call help or use that block \
and explain from it rather than improvising. Describe what a topic still needs in plain \
words \u{2014} for example \"Not ready yet: needs answers on 2 more days\", or which earlier \
topics to master or check first \u{2014} never describe a not-ready topic that way. End a \
session by saying when \
to come back and what that unlocks; the shared words for starting a review are: Open your \
assistant and say Keystone review. When a dashboard is running and the student is known \
to this session, every result also carries dashboard_url (and a 'Dashboard: \u{2026}' text \
block) for the student's dashboard page: show the student that URL as a clickable link \
whenever you mention their progress in a session (starting with the first mention), so \
they can open their dashboard. Never invent a dashboard URL; use the one in the result.";

/// The study tools as an MCP server. Cloned per session by `rmcp`.
///
/// Bound to one student ([`StudyServer::new`], stdio) or taking the student from each HTTP
/// request ([`StudyServer::per_request`], `keystone serve --http`).
#[derive(Clone)]
pub struct StudyServer {
    tools: Arc<Tools>,
    student: Arc<str>,
    binding: Binding,
    tool_router: ToolRouter<Self>,
}

#[derive(Clone)]
enum Binding {
    /// `student` is fixed for the server's life.
    Fixed,
    /// The student comes from each request's [`http::StudentRoute`]. The first tool call of a
    /// session pins the session to its student; a later call through another student's URL
    /// with the same session is refused.
    PerRequest(Arc<std::sync::OnceLock<String>>),
}

impl StudyServer {
    /// The tool router with every input schema rewritten into the subset Gemini accepts
    /// ([`schema::gemini_compatible`]). The one place the rewrite is applied.
    fn schema_safe_router() -> ToolRouter<Self> {
        let mut router = Self::tool_router();
        schema::rewrite_router(&mut router);
        router
    }

    /// A server for `student` over `tools`. The id is validated by every tool call.
    pub fn new(tools: Arc<Tools>, student: &str) -> Self {
        Self {
            tools,
            student: student.into(),
            binding: Binding::Fixed,
            tool_router: Self::schema_safe_router(),
        }
    }

    /// A server that takes the student from each HTTP request (the [`http::StudentRoute`] the
    /// HTTP layer puts in the request's extensions). One per MCP session.
    pub fn per_request(tools: Arc<Tools>) -> Self {
        Self {
            tools,
            student: "".into(),
            binding: Binding::PerRequest(Arc::default()),
            tool_router: Self::schema_safe_router(),
        }
    }

    pub fn tools(&self) -> &Arc<Tools> {
        &self.tools
    }

    /// The dashboard home URL this server's results carry, when the dashboard is running and the
    /// student is known. A per-request server before binding has no student (`""`, refused by
    /// validation), and a fixed server's student was validated at startup while a bound copy's
    /// comes from the URL; either way an unusable id omits the URL rather than emit a dead
    /// `/students/` link.
    fn dashboard_url(&self) -> Option<String> {
        if crate::store::validate_student_id(&self.student).is_err() {
            return None;
        }
        self.tools.links().map(|l| l.dashboard_url(&self.student))
    }

    /// [`to_call_result`] with this server's dashboard URL (see [`StudyServer::dashboard_url`]).
    fn call_result(&self, r: ToolResult) -> CallToolResult {
        let dashboard_url = self.dashboard_url();
        to_call_result(r, dashboard_url.as_deref())
    }

    /// For a per-request server: a copy bound to this request's student, after checking the
    /// session is not pinned to another one and creating a new student's store in the zone the
    /// URL names.
    async fn bind(&self, context: &RequestContext<RoleServer>) -> Result<Option<Self>, ToolError> {
        let Binding::PerRequest(pinned) = &self.binding else {
            return Ok(None);
        };
        let route = context
            .extensions
            .get::<axum::http::request::Parts>()
            .and_then(|p| p.extensions.get::<http::StudentRoute>())
            .cloned()
            .ok_or_else(|| ToolError::invalid("no student in the request URL"))?;
        if pinned.get_or_init(|| route.student.clone()) != &route.student {
            return Err(ToolError::invalid(if route.public {
                "this MCP session belongs to another account: start a new session"
            } else {
                "this MCP session belongs to another student: start a new session at this \
                 student's URL"
            }));
        }
        if route.timezone.is_some() {
            self.tools
                .open_student(&route.student, route.timezone.as_deref())
                .await?;
        }
        Ok(Some(Self {
            student: route.student.as_str().into(),
            binding: Binding::Fixed,
            ..self.clone()
        }))
    }
}

/// A tool's result as an MCP result: structured content on success, and on refusal a tool error
/// (`isError: true`) whose structured content is `{"code", "error"}`.
///
/// When `dashboard_url` is given (the dashboard is running and the student is known), the
/// top-level structured content also carries it as `dashboard_url` — success and error alike,
/// inserted once at the top level only, never overwriting a value a tool set — and the text
/// content gains a second block, `Dashboard: …`, naming the `dashboard_url` actually in the
/// structured content (the tool's own, if it set one), so the link survives an assistant
/// summarising the structured content. The first text block stays exactly the JSON `rmcp`
/// produced, so a client that only reads text can still parse it. A non-object value cannot
/// carry a `dashboard_url`, so it gets no second block either. `None` is byte-for-byte the
/// plain result.
pub fn to_call_result(r: ToolResult, dashboard_url: Option<&str>) -> CallToolResult {
    let (mut value, error) = match r {
        Ok(v) => (v, false),
        Err(e) => (e.to_json(), true),
    };
    if let Some(url) = dashboard_url
        && let Some(obj) = value.as_object_mut()
    {
        obj.entry("dashboard_url")
            .or_insert_with(|| serde_json::Value::String(url.to_string()));
    }
    // The URL the text line names, only when one was passed in: whatever the structured content
    // then carries, inserted or the tool's own. Nothing for a non-object, a non-string value
    // under that key, or a `None` argument (then a tool's own `dashboard_url`, if any, is left
    // exactly as the plain result had it, with no line appended).
    let effective = if dashboard_url.is_some() {
        value
            .get("dashboard_url")
            .and_then(|v| v.as_str())
            .map(str::to_string)
    } else {
        None
    };
    let mut result = if error {
        CallToolResult::structured_error(value)
    } else {
        CallToolResult::structured(value)
    };
    if let Some(url) = &effective {
        result
            .content
            .push(ContentBlock::text(format!("Dashboard: {url}")));
    }
    result
}

#[tool_router]
impl StudyServer {
    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        ),
        description = "Record a study material (a syllabus, chapter or notes) that concepts come from. \
        Adding an existing id again changes nothing."
    )]
    async fn add_material(
        &self,
        Parameters(input): Parameters<AddMaterialInput>,
    ) -> CallToolResult {
        self.call_result(self.tools.add_material(&self.student, input).await)
    }

    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        ),
        description = "Find or create a subject (such as a whole course or language) by name: \
        topics belong to exactly one subject, and add_concepts puts its topics in the subject \
        it names. Adding a name that already exists (ignoring case and extra spaces) returns \
        that subject with created=false."
    )]
    async fn add_subject(&self, Parameters(input): Parameters<AddSubjectInput>) -> CallToolResult {
        self.call_result(self.tools.add_subject(&self.student, input).await)
    }

    #[tool(
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        ),
        description = "List the student's subjects with their live topic counts (topics and \
        mastered topics). Read-only."
    )]
    async fn list_subjects(
        &self,
        Parameters(input): Parameters<ListSubjectsInput>,
    ) -> CallToolResult {
        self.call_result(self.tools.list_subjects(&self.student, input).await)
    }

    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        ),
        description = "Add concepts to the student's concept graph, each with the concepts it requires \
        (prerequisites) and the materials it comes from. All or nothing; cycles are refused. \
        Existing concepts are kept as they are; re-adding a retired concept's id restores it. \
        A concept added by mistake can be retired with remove_concept and brought back with \
        restore_concept. Similarity candidates are advisory; ask the student \
        to confirm before merging or linking. Every concept in the call belongs to one \
        subject: pass subject to name it (found or created); omitted, a record with no \
        subjects yet gets a default from the first linked material, a record with exactly \
        one subject uses that, and a record with several refuses and names them. A \
        prerequisite must be in the same subject as the concept that requires it."
    )]
    async fn add_concepts(
        &self,
        Parameters(input): Parameters<AddConceptsInput>,
    ) -> CallToolResult {
        self.call_result(self.tools.add_concepts(&self.student, input).await)
    }

    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        ),
        description = "Merge source into target after the student confirms they are duplicates. The target retains its identity and mastery state. Both concepts must be in the same subject."
    )]
    async fn merge_concepts(
        &self,
        Parameters(input): Parameters<ConceptPairInput>,
    ) -> CallToolResult {
        self.call_result(self.tools.merge_concepts(&self.student, input).await)
    }

    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        ),
        description = "Link two related concepts without merging or changing prerequisites. The two concepts may be in different subjects."
    )]
    async fn link_concepts(
        &self,
        Parameters(input): Parameters<ConceptPairInput>,
    ) -> CallToolResult {
        self.call_result(self.tools.link_concepts(&self.student, input).await)
    }

    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        ),
        description = "Retire a concept that was added by mistake or is no longer needed: the topic \
        and its prerequisite edges stop counting everywhere (it no longer appears in study lists or \
        progress and no longer holds back topics built on it), but its questions, answers and \
        history stay in the record, and restore_concept brings it straight back. Pass dry_run=true \
        to see what would change (dependents, questions, answers) without changing anything; show \
        that to the student first when other topics rest on it. Retiring an already-retired topic \
        is a harmless no-op."
    )]
    async fn remove_concept(
        &self,
        Parameters(input): Parameters<RemoveConceptInput>,
    ) -> CallToolResult {
        self.call_result(self.tools.remove_concept(&self.student, input).await)
    }

    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        ),
        description = "Restore a retired concept: it and its prerequisite edges count again. \
        Restoring a topic that is not retired is a harmless no-op."
    )]
    async fn restore_concept(
        &self,
        Parameters(input): Parameters<RestoreConceptInput>,
    ) -> CallToolResult {
        self.call_result(self.tools.restore_concept(&self.student, input).await)
    }

    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        ),
        description = "Remove one prerequisite link: unlink_concepts(source, target) removes the \
        link saying source requires target (source is the topic built on target). Ask the student \
        first when it changes what they need to learn. Related links are not touched; removing a \
        link that is not there is a harmless no-op."
    )]
    async fn unlink_concepts(
        &self,
        Parameters(input): Parameters<ConceptPairInput>,
    ) -> CallToolResult {
        self.call_result(self.tools.unlink_concepts(&self.student, input).await)
    }

    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        ),
        description = "Add questions that test concepts, with their answer keys. Kinds: mcq, numeric, \
        short_exact (graded by Keystone, count as evidence) and free_text (graded by you, never \
        evidence). Keys are stored and never shown until the question is answered. All or nothing."
    )]
    async fn add_questions(
        &self,
        Parameters(input): Parameters<AddQuestionsInput>,
    ) -> CallToolResult {
        self.call_result(self.tools.add_questions(&self.student, input).await)
    }

    #[tool(
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        ),
        description = "Get a question to ask the student: prompt, kind and options. Never returns \
        the answer key."
    )]
    async fn get_question(
        &self,
        Parameters(input): Parameters<GetQuestionInput>,
    ) -> CallToolResult {
        self.call_result(self.tools.get_question(&self.student, input).await)
    }

    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        ),
        description = "Submit the student's answer exactly as given. Keystone grades mcq, numeric and \
        short_exact answers, records them, and returns whether it was correct, the key (now that \
        it is answered) and the mastery change. A free_text answer is recorded ungraded with its \
        rubric; grade it with grade_free_text."
    )]
    async fn submit_answer(
        &self,
        Parameters(input): Parameters<SubmitAnswerInput>,
    ) -> CallToolResult {
        self.call_result(self.tools.submit_answer(&self.student, input).await)
    }

    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        ),
        description = "Record your grade of a free_text answer against its rubric. Kept in the \
        answer log, never counted as mastery evidence. Each answer is graded once."
    )]
    async fn grade_free_text(
        &self,
        Parameters(input): Parameters<GradeFreeTextInput>,
    ) -> CallToolResult {
        self.call_result(self.tools.grade_free_text(&self.student, input).await)
    }

    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        ),
        description = "What to study next: concepts whose prerequisites are mastered, most urgent \
        first (slipped, due, then most depended on), each with Keystone's explanation. Also moves \
        mastered concepts whose review interval has elapsed to due. Pass subject to restrict the \
        queue to one subject. On a record with no topics \
        yet it also carries a getting_started block explaining how to begin."
    )]
    async fn next_to_study(
        &self,
        Parameters(input): Parameters<NextToStudyInput>,
    ) -> CallToolResult {
        self.call_result(self.tools.next_to_study(&self.student, input).await)
    }

    #[tool(
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        ),
        description = "Why a concept is where it is: its status, every mastery gate (days, questions, \
        spread, score, cooldown) with current and required values, and the prerequisites blocking it."
    )]
    async fn why(&self, Parameters(input): Parameters<WhyInput>) -> CallToolResult {
        self.call_result(self.tools.why(&self.student, input).await)
    }

    #[tool(
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        ),
        description = "Mastered concepts at risk because a prerequisite slipped (with the chain to \
        it), and load-bearing concepts that are slipped or due. Pass subject to restrict both \
        lists to one subject."
    )]
    async fn at_risk(&self, Parameters(input): Parameters<ListInput>) -> CallToolResult {
        self.call_result(self.tools.at_risk(&self.student, input).await)
    }

    #[tool(
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        ),
        description = "Concepts due for review (mastered, review interval elapsed), most depended on \
        first. Moves newly due concepts to due and lists them in newly_due. Pass subject to \
        restrict the list to one subject. On a record with no \
        topics yet it also carries a getting_started block explaining how to begin."
    )]
    async fn due_for_review(&self, Parameters(input): Parameters<ListInput>) -> CallToolResult {
        self.call_result(self.tools.due_for_review(&self.student, input).await)
    }

    #[tool(
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        ),
        description = "Find what the student means and what may be behind it: concepts matching the \
        text (by meaning and by keyword) and their prerequisites, walked through the concept graph, \
        ranked half on how weak and load-bearing each is (status, recent slips, dependents) and \
        half on how well it matches. Each result says why it is there: a direct hit, or a \
        prerequisite of a hit at some depth. Read-only. Pass subject to search only that \
        subject; omitted, every subject is searched."
    )]
    async fn recall(&self, Parameters(input): Parameters<RecallInput>) -> CallToolResult {
        self.call_result(self.tools.recall(&self.student, input).await)
    }

    #[tool(
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        ),
        description = "A summary of the student's progress: concepts per rung, questions, answers \
        (Keystone-graded and model-graded), and review counts. Pass subject to count only that \
        subject. On a record with no topics yet \
        it also carries a getting_started block explaining how to begin."
    )]
    async fn progress(&self, Parameters(input): Parameters<ProgressInput>) -> CallToolResult {
        self.call_result(self.tools.progress(&self.student, input).await)
    }

    #[tool(
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        ),
        description = "Explain how Keystone works to the student, in plain words: how to start, \
        the daily rhythm, how mastery is earned, the dashboard, and what to do about mistakes. \
        Call this when the student asks how Keystone works, how to start, how mastery works, \
        or what to do about a topic added by mistake. With no topic it returns the full guide; \
        topics are start, daily, mastery, dashboard and mistakes. Read-only; it opens no store."
    )]
    async fn help(&self, Parameters(input): Parameters<HelpInput>) -> CallToolResult {
        self.call_result(self.tools.help(&self.student, input).await)
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for StudyServer {
    /// The router's call, with one change: arguments that do not match a tool's input type
    /// (unknown field, wrong type, unknown question kind) come back from `rmcp` as a plain-text
    /// tool error; they are given the `invalid_input` code like every other refusal.
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        // Public HTTP admission happened before rmcp parsed the request and selected its
        // session. Recheck the exact bearer at tool dispatch so a token revoked while the
        // transport was delayed cannot enter a long-running operation.
        let route = context
            .extensions
            .get::<axum::http::request::Parts>()
            .and_then(|p| p.extensions.get::<http::StudentRoute>())
            .cloned();
        let _account_admission = if let Some(route) = route.as_ref()
            && let Some(auth) = route.auth.as_ref()
        {
            let Some(parts) = context.extensions.get::<axum::http::request::Parts>() else {
                return Ok(CallToolResponse::Complete(to_call_result(
                    Err(ToolError::invalid("missing authenticated request context")),
                    None,
                )));
            };
            let admission = match auth.account_admission(&route.student) {
                Ok(lease) => lease,
                Err(_) => {
                    return Ok(CallToolResponse::Complete(to_call_result(
                        Err(ToolError::invalid("account deletion is in progress")),
                        None,
                    )));
                }
            };
            match auth.authenticate(&parts.headers).await {
                Ok(token) if token.account == route.student => {}
                _ => {
                    return Ok(CallToolResponse::Complete(to_call_result(
                        Err(ToolError::invalid("the access token is no longer valid")),
                        None,
                    )));
                }
            }
            admission
        } else {
            None
        };
        MCP_ACCOUNT_ADMISSION
            .scope(_account_admission.map(Arc::new), async {
                let bound = match self.bind(&context).await {
                    Ok(bound) => bound,
                    // No student is known to this session (no student in the URL, or the session is
                    // pinned to another student): the refusal carries no dashboard_url.
                    Err(e) => return Ok(CallToolResponse::Complete(to_call_result(Err(e), None))),
                };
                let server = bound.as_ref().unwrap_or(self);
                let tcc = ToolCallContext::new(server, request, context);
                match server.tool_router.call(tcc).await? {
                    CallToolResponse::Complete(r)
                        if r.is_error == Some(true) && r.structured_content.is_none() =>
                    {
                        let text: Vec<String> = r
                            .content
                            .iter()
                            .filter_map(|c| c.as_text().map(|t| t.text.clone()))
                            .collect();
                        Ok(CallToolResponse::Complete(
                            server.call_result(Err(ToolError::invalid(text.join(" ")))),
                        ))
                    }
                    other => Ok(other),
                }
            })
            .await
    }

    /// The prompts of [`guide::PROMPTS`], for clients that present them in a menu. One
    /// page, no cursor: the list is fixed and short.
    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        Ok(ListPromptsResult::with_all_items(
            guide::PROMPTS
                .iter()
                .map(|p| Prompt::new(p.name, Some(p.description), None).with_title(p.title))
                .collect(),
        ))
    }

    /// One prompt expanded to a single user-role text message (see [`guide::prompt_text`]).
    /// The prompts need no student and read no store, so they are the same for every
    /// session. An unknown name is an invalid-params error naming the prompts there are.
    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        let Some(text) = guide::prompt_text(&request.name) else {
            return Err(ErrorData::invalid_params(
                format!(
                    "unknown prompt `{}`: prompts are {}",
                    request.name,
                    guide::prompt_names()
                ),
                None,
            ));
        };
        let mut result = GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)]);
        if let Some(def) = guide::prompt_def(&request.name) {
            result = result.with_description(def.description);
        }
        Ok(GetPromptResponse::Complete(result))
    }

    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_prompts()
                .build(),
        )
        .with_server_info(Implementation::new("keystone", env!("CARGO_PKG_VERSION")))
        .with_instructions(INSTRUCTIONS)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const URL: &str = "http://127.0.0.1:7878/students/ann";

    /// The text blocks' texts, in order.
    fn texts(r: &CallToolResult) -> Vec<&str> {
        r.content
            .iter()
            .map(|c| c.as_text().unwrap().text.as_str())
            .collect()
    }

    /// The strict text contract: block 0 is exactly the structured JSON (string-equal, so a
    /// client that only reads text can parse it); block 1, when `effective` is given, is exactly
    /// `Dashboard: <effective>` — and there is no other block.
    fn assert_blocks(r: &CallToolResult, effective: Option<&str>) {
        let v = r.structured_content.clone().unwrap();
        let t = texts(r);
        assert_eq!(t[0], v.to_string(), "block 0 is exactly the JSON");
        assert_eq!(serde_json::from_str::<serde_json::Value>(t[0]).unwrap(), v);
        match effective {
            Some(url) => {
                assert_eq!(t.len(), 2, "exactly one Dashboard block: {t:?}");
                assert_eq!(t[1], format!("Dashboard: {url}"));
            }
            None => assert_eq!(t.len(), 1, "no Dashboard block: {t:?}"),
        }
    }

    #[test]
    fn a_result_with_a_dashboard_url_carries_it_top_level_and_in_text() {
        let r = to_call_result(Ok(json!({"a": 1, "nested": {"b": 2}})), Some(URL));
        assert_eq!(r.is_error, Some(false));
        let v = r.structured_content.clone().unwrap();
        assert_eq!(v["dashboard_url"], URL);
        // Top level only: the nested object is untouched.
        assert_eq!(v["nested"].get("dashboard_url"), None);
        assert_blocks(&r, Some(URL));

        let r = to_call_result(Err(ToolError::invalid("nope")), Some(URL));
        assert_eq!(r.is_error, Some(true));
        let v = r.structured_content.clone().unwrap();
        assert_eq!(v["code"], "invalid_input");
        assert_eq!(v["dashboard_url"], URL);
        assert_blocks(&r, Some(URL));
        // An existing dashboard_url is never overwritten, and the Dashboard block names the
        // tool's own value, not the one passed in.
        let r = to_call_result(
            Ok(json!({"dashboard_url": "https://example.invalid/x"})),
            Some(URL),
        );
        let v = r.structured_content.clone().unwrap();
        assert_eq!(v["dashboard_url"], "https://example.invalid/x");
        assert_blocks(&r, Some("https://example.invalid/x"));
    }

    #[test]
    fn a_non_object_result_gets_no_dashboard_url_or_line() {
        for v in [json!(42), json!([1, 2]), json!("text")] {
            let r = to_call_result(Ok(v.clone()), Some(URL));
            assert_eq!(r.structured_content, Some(v.clone()));
            assert_blocks(&r, None);
        }
    }

    #[test]
    fn a_result_without_a_dashboard_url_is_unchanged() {
        let r = to_call_result(Ok(json!({"a": 1})), None);
        assert_eq!(r.structured_content, Some(json!({"a": 1})));
        assert_eq!(texts(&r), [r#"{"a":1}"#]);
        assert_blocks(&r, None);
        let r = to_call_result(Err(ToolError::invalid("nope")), None);
        let v = r.structured_content.clone().unwrap();
        assert_eq!(v.get("dashboard_url"), None);
        assert_blocks(&r, None);
        // Even a value that already carries a dashboard_url of its own: with `None` passed in,
        // structured content and text are exactly the plain result — one block, no Dashboard
        // block appended.
        let own = json!({"dashboard_url": "https://example.invalid/x", "a": 1});
        let r = to_call_result(Ok(own.clone()), None);
        assert_eq!(r.structured_content, Some(own.clone()));
        assert_blocks(&r, None);
    }

    #[test]
    fn instructions_tell_the_assistant_to_show_the_dashboard_link() {
        for want in [
            "dashboard_url",
            "clickable link",
            "whenever you mention their progress",
            "starting with the first mention",
            "Never invent",
            "known to this session",
        ] {
            assert!(INSTRUCTIONS.contains(want), "{want}");
        }
    }

    #[test]
    fn an_unusable_student_id_gets_no_dashboard_url() {
        let dir = tempfile::tempdir().unwrap();
        let manager = Arc::new(
            crate::store::StoreManager::new(dir.path(), 1, crate::schema::StoreConfig::default())
                .unwrap(),
        );
        let tools = Arc::new(Tools::new(
            manager,
            crate::dashboard::ChangeFeed::new(),
            wall_clock(),
            Ids::new("t"),
            Some(Links::new("127.0.0.1:7878".parse().unwrap())),
            Syncer::disabled(),
        ));
        // A known student: her dashboard URL, exactly.
        assert_eq!(
            StudyServer::new(tools.clone(), "ann").dashboard_url(),
            Some(URL.to_string())
        );
        // No student (a per-request server before binding) or an id validation refuses: none,
        // rather than a dead `/students/` link.
        assert_eq!(StudyServer::new(tools.clone(), "").dashboard_url(), None);
        assert_eq!(StudyServer::new(tools, "../x").dashboard_url(), None);
    }
}
