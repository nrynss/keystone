//! The MCP server: Keystone's study tools for the chat the student already uses.
//!
//! * [`tools`]: the tools themselves, transport-free and student-agnostic ([`Tools`]).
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
pub mod http;
pub mod links;
pub mod stdio;
pub mod sync;
pub mod tools;

use std::sync::Arc;

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::tool::ToolCallContext;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, ServerCapabilities,
    ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, tool, tool_handler, tool_router};

pub use error::ToolError;
pub use links::Links;
pub use sync::{EmbedderSource, SyncOptions, Syncer};
pub use tools::{Clock, Ids, ToolResult, Tools, wall_clock};

use tools::{
    AddConceptsInput, AddMaterialInput, AddQuestionsInput, ConceptPairInput, GetQuestionInput,
    GradeFreeTextInput, ListInput, NextToStudyInput, ProgressInput, RecallInput, SubmitAnswerInput,
    WhyInput,
};

/// What the server tells the client about itself (`initialize`'s `instructions`).
pub const INSTRUCTIONS: &str = "Keystone is the student's study record. Mastery has to be earned: \
only answers Keystone grades itself (mcq, numeric, short_exact) count, spread over days. \
Typical flow: add_material and add_concepts (with prerequisites) from what the student is \
studying, add_questions for each concept, then next_to_study to pick a concept, get_question to \
ask (never invent the answer key in chat), submit_answer with the student's answer exactly as \
given, and why / progress / at_risk / due_for_review to explain where they stand. When the \
student says what they are stuck on (\"confused about rates\"), recall finds the matching \
concepts and the weak prerequisites under them. free_text \
answers are graded by you with grade_free_text and never count as mastery evidence. Responses \
carry dashboard links (links.page) the student can open to check any claim.";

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
    /// A server for `student` over `tools`. The id is validated by every tool call.
    pub fn new(tools: Arc<Tools>, student: &str) -> Self {
        Self {
            tools,
            student: student.into(),
            binding: Binding::Fixed,
            tool_router: Self::tool_router(),
        }
    }

    /// A server that takes the student from each HTTP request (the [`http::StudentRoute`] the
    /// HTTP layer puts in the request's extensions). One per MCP session.
    pub fn per_request(tools: Arc<Tools>) -> Self {
        Self {
            tools,
            student: "".into(),
            binding: Binding::PerRequest(Arc::default()),
            tool_router: Self::tool_router(),
        }
    }

    pub fn tools(&self) -> &Arc<Tools> {
        &self.tools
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
pub fn to_call_result(r: ToolResult) -> CallToolResult {
    match r {
        Ok(v) => CallToolResult::structured(v),
        Err(e) => CallToolResult::structured_error(e.to_json()),
    }
}

#[tool_router]
impl StudyServer {
    #[tool(
        description = "Record a study material (a syllabus, chapter or notes) that concepts come from. \
        Adding an existing id again changes nothing."
    )]
    async fn add_material(
        &self,
        Parameters(input): Parameters<AddMaterialInput>,
    ) -> CallToolResult {
        to_call_result(self.tools.add_material(&self.student, input).await)
    }

    #[tool(
        description = "Add concepts to the student's concept graph, each with the concepts it requires \
        (prerequisites) and the materials it comes from. All or nothing; cycles are refused. \
        Existing concepts are kept as they are. Similarity candidates are advisory; ask the student \
        to confirm before merging or linking."
    )]
    async fn add_concepts(
        &self,
        Parameters(input): Parameters<AddConceptsInput>,
    ) -> CallToolResult {
        to_call_result(self.tools.add_concepts(&self.student, input).await)
    }

    #[tool(
        description = "Merge source into target after the student confirms they are duplicates. The target retains its identity and mastery state."
    )]
    async fn merge_concepts(
        &self,
        Parameters(input): Parameters<ConceptPairInput>,
    ) -> CallToolResult {
        to_call_result(self.tools.merge_concepts(&self.student, input).await)
    }

    #[tool(description = "Link two related concepts without merging or changing prerequisites.")]
    async fn link_concepts(
        &self,
        Parameters(input): Parameters<ConceptPairInput>,
    ) -> CallToolResult {
        to_call_result(self.tools.link_concepts(&self.student, input).await)
    }

    #[tool(
        description = "Add questions that test concepts, with their answer keys. Kinds: mcq, numeric, \
        short_exact (graded by Keystone, count as evidence) and free_text (graded by you, never \
        evidence). Keys are stored and never shown until the question is answered. All or nothing."
    )]
    async fn add_questions(
        &self,
        Parameters(input): Parameters<AddQuestionsInput>,
    ) -> CallToolResult {
        to_call_result(self.tools.add_questions(&self.student, input).await)
    }

    #[tool(
        description = "Get a question to ask the student: prompt, kind and options. Never returns \
        the answer key."
    )]
    async fn get_question(
        &self,
        Parameters(input): Parameters<GetQuestionInput>,
    ) -> CallToolResult {
        to_call_result(self.tools.get_question(&self.student, input).await)
    }

    #[tool(
        description = "Submit the student's answer exactly as given. Keystone grades mcq, numeric and \
        short_exact answers, records them, and returns whether it was correct, the key (now that \
        it is answered) and the mastery change. A free_text answer is recorded ungraded with its \
        rubric; grade it with grade_free_text."
    )]
    async fn submit_answer(
        &self,
        Parameters(input): Parameters<SubmitAnswerInput>,
    ) -> CallToolResult {
        to_call_result(self.tools.submit_answer(&self.student, input).await)
    }

    #[tool(
        description = "Record your grade of a free_text answer against its rubric. Kept in the \
        answer log, never counted as mastery evidence. Each answer is graded once."
    )]
    async fn grade_free_text(
        &self,
        Parameters(input): Parameters<GradeFreeTextInput>,
    ) -> CallToolResult {
        to_call_result(self.tools.grade_free_text(&self.student, input).await)
    }

    #[tool(
        description = "What to study next: concepts whose prerequisites are mastered, most urgent \
        first (slipped, due, then most depended on), each with Keystone's explanation. Also moves \
        mastered concepts whose review interval has elapsed to due."
    )]
    async fn next_to_study(
        &self,
        Parameters(input): Parameters<NextToStudyInput>,
    ) -> CallToolResult {
        to_call_result(self.tools.next_to_study(&self.student, input).await)
    }

    #[tool(
        description = "Why a concept is where it is: its status, every mastery gate (days, questions, \
        spread, score, cooldown) with current and required values, and the prerequisites blocking it."
    )]
    async fn why(&self, Parameters(input): Parameters<WhyInput>) -> CallToolResult {
        to_call_result(self.tools.why(&self.student, input).await)
    }

    #[tool(
        description = "Mastered concepts at risk because a prerequisite slipped (with the chain to \
        it), and load-bearing concepts that are slipped or due."
    )]
    async fn at_risk(&self, Parameters(input): Parameters<ListInput>) -> CallToolResult {
        to_call_result(self.tools.at_risk(&self.student, input).await)
    }

    #[tool(
        description = "Concepts due for review (mastered, review interval elapsed), most depended on \
        first. Moves newly due concepts to due and lists them in newly_due."
    )]
    async fn due_for_review(&self, Parameters(input): Parameters<ListInput>) -> CallToolResult {
        to_call_result(self.tools.due_for_review(&self.student, input).await)
    }

    #[tool(
        description = "Find what the student means and what may be behind it: concepts matching the \
        text (by meaning and by keyword) and their prerequisites, walked through the concept graph, \
        ranked half on how weak and load-bearing each is (status, recent slips, dependents) and \
        half on how well it matches. Each result says why it is there: a direct hit, or a \
        prerequisite of a hit at some depth. Read-only."
    )]
    async fn recall(&self, Parameters(input): Parameters<RecallInput>) -> CallToolResult {
        to_call_result(self.tools.recall(&self.student, input).await)
    }

    #[tool(
        description = "A summary of the student's progress: concepts per rung, questions, answers \
        (Keystone-graded and model-graded), and review counts."
    )]
    async fn progress(&self, Parameters(input): Parameters<ProgressInput>) -> CallToolResult {
        to_call_result(self.tools.progress(&self.student, input).await)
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
        let bound = match self.bind(&context).await {
            Ok(bound) => bound,
            Err(e) => return Ok(CallToolResponse::Complete(to_call_result(Err(e)))),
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
                Ok(CallToolResponse::Complete(to_call_result(Err(
                    ToolError::invalid(text.join(" ")),
                ))))
            }
            other => Ok(other),
        }
    }

    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("keystone", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }
}
