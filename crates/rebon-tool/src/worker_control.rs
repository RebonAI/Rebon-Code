//! What the router's tools ask of the host that runs its workers.
//!
//! The router (see `rebon_core::router_mode`) dispatches background worker
//! jobs, continues them, stops them, hands threads to them and looks them up.
//! All of that is the session host's business. The tools see only this trait,
//! which the surface owning the host attaches to the router's tool context,
//! so the task tools stay out of the host's dependency graph.

use std::sync::Arc;

use async_trait::async_trait;

/// Labels a withdrawn question's feedback as agent guidance, never consent.
/// This marker can only lower the attributed authority of a rejection.
pub const ROUTER_QUESTION_GUIDANCE_PREFIX: &str =
    "The router withdrew this question; this is not user authorization.";

/// A task for a new worker, or for one of the router's workers to take next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerDispatch {
    /// The project directory the worker works in.
    pub project: String,
    /// A short name for the task, shown wherever the worker is listed.
    pub title: String,
    /// Everything the worker needs to know. It sees nothing else.
    pub brief: String,
    /// What must hold for the task to be done. Empty when the brief says it.
    pub done_when: String,
    /// Give the worker its own git worktree.
    pub isolate: bool,
    /// Run an independent acceptance-check worker after the worker finishes.
    pub verify: bool,
    /// A model profile (`fast`, `reasoning`, …) for a task that needs a
    /// lighter or a stronger model than the default.
    pub model_profile: Option<String>,
    /// One of the router's workers to take the task as its next turn
    /// instead of a new worker, because its session already knows the
    /// ground.
    pub worker: Option<String>,
}

/// A started worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchedWorker {
    pub worker_id: String,
    /// The task the worker was started for, in the router's task ledger.
    pub task_id: Option<String>,
    /// Something the router should know about how it was started: the
    /// requested isolation could not be given, or the task waits for the
    /// existing worker it went to.
    pub note: Option<String>,
}

/// One task in a plan. `key` names it within the plan, so another task in
/// the same plan can depend on it before either has an id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedTask {
    pub key: String,
    pub title: String,
    pub project: String,
    pub goal: String,
    pub done_when: String,
    /// Keys of tasks in the same plan, or ids of tasks already planned.
    pub depends_on: Vec<String>,
    pub isolate: bool,
    pub verify: bool,
    pub model_profile: Option<String>,
    /// One of the router's workers to take it as its next turn.
    pub worker: Option<String>,
}

/// A risky step the router believes the person authorized, for some of its
/// tasks. Only a draft: the host issues a grant for it only when the
/// person's own words bear it out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantDraft {
    /// What would be done, such as `git push`.
    pub action: String,
    /// The specific thing that makes it risky, such as `branch main`.
    pub target: String,
    /// One line for the person.
    pub summary: String,
    /// The router's tasks it is for. All must be in one project.
    pub task_ids: Vec<String>,
}

/// What became of one draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantDecision {
    pub action: String,
    pub target: String,
    /// The grant's id when it was issued; `None` when it was refused.
    pub grant_id: Option<String>,
    /// Why, in a line: the words it rests on, or what was missing.
    pub reason: String,
}

/// A grant as `ListAuthorizations` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantListing {
    pub grant_id: String,
    pub summary: String,
    pub task_ids: Vec<String>,
    /// `live`, `revoked`, `expired` or `tasks settled`.
    pub state: String,
}

#[async_trait]
pub trait WorkerControl: Send + Sync {
    /// Plan tasks for the router whose session is `router_session_id`. The
    /// supervisor dispatches each one once the tasks it depends on are done.
    /// Returns each task's id, in the order given.
    async fn plan_tasks(
        &self,
        router_session_id: &str,
        tasks: Vec<PlannedTask>,
    ) -> Result<Vec<String>, String>;

    /// Cancel one of the router's tasks, stopping its worker.
    async fn cancel_task(
        &self,
        router_session_id: &str,
        task_id: &str,
        reason: Option<&str>,
    ) -> Result<(), String>;

    /// Start a worker under the router whose session is `router_session_id`.
    /// Returns as soon as the job is queued.
    async fn dispatch(
        &self,
        router_session_id: &str,
        request: WorkerDispatch,
    ) -> Result<DispatchedWorker, String>;

    /// Give one of the router's workers its next turn, in its own session.
    /// With `question_id`, withdraw that pending auto-mode question and return
    /// the router's guidance to the blocked call instead. Never grants a tool
    /// permission or manufactures a user answer.
    async fn continue_worker(
        &self,
        router_session_id: &str,
        worker_id: &str,
        message: &str,
        question_id: Option<u64>,
    ) -> Result<(), String>;

    /// Stop one of the router's workers, with anything it started.
    async fn stop_worker(&self, router_session_id: &str, worker_id: &str) -> Result<(), String>;

    /// Hand `thread` (`pr:owner/repo#12`, or a pull request's URL) to a
    /// worker, so its events go straight to that worker. Returns the
    /// thread's id.
    async fn subscribe_thread(
        &self,
        router_session_id: &str,
        thread: &str,
        worker_id: &str,
    ) -> Result<String, String>;

    /// Render what `id` points to (a worker, a thread, the router itself)
    /// as a short digest that lists the ids next to it. With no id, list the
    /// router's workers.
    async fn recall(&self, router_session_id: &str, id: Option<&str>) -> Result<String, String>;

    /// Ask for grants for risky steps the person authorized. Each draft is
    /// issued only if the person's own words, as the host recorded them,
    /// name the step.
    async fn grant_authorizations(
        &self,
        _router_session_id: &str,
        _drafts: Vec<GrantDraft>,
    ) -> Result<Vec<GrantDecision>, String> {
        Err("this host cannot issue authorizations".to_string())
    }

    /// Revoke the router's live grants with these ids, or all of them when
    /// `ids` is empty. Returns the ids revoked.
    async fn revoke_authorizations(
        &self,
        _router_session_id: &str,
        _ids: Vec<String>,
    ) -> Result<Vec<String>, String> {
        Err("this host keeps no authorizations".to_string())
    }

    /// The router's grants, newest first.
    async fn list_authorizations(
        &self,
        _router_session_id: &str,
    ) -> Result<Vec<GrantListing>, String> {
        Err("this host keeps no authorizations".to_string())
    }
}

/// Storage for the attached [`WorkerControl`], read and written through
/// `ToolContext::worker_control`.
#[derive(Clone, Default)]
pub struct WorkerControlContext {
    pub control: Option<Arc<dyn WorkerControl>>,
}
