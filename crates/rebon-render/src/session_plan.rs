//! Incremental and batch session-plan projection from transcript entries.
//!
//! Prefers the `TaskCreate` / `TaskUpdate` timeline and falls back to the
//! latest legacy `TodoWrite` call. A completed plan closes when the next real
//! user prompt arrives.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MAX_INCREMENTAL_PLAN_ITEMS: usize = 4_096;
pub const MAX_PRIOR_RESULT_FINGERPRINTS: usize = 131_072;
pub const RESULT_ID_FINGERPRINT_BYTES: usize = std::mem::size_of::<[u64; 2]>();

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlanStepStatus {
    Pending,
    Active,
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionPlanStep {
    pub text: String,
    pub status: PlanStepStatus,
}

#[derive(Clone, Debug)]
struct ParsedTaskPlanEntry {
    id: String,
    text: String,
    status: PlanStepStatus,
    deleted: bool,
}

#[derive(Clone)]
enum RetainedTaskOperation {
    Create {
        result_id: String,
        fallback_text: Option<String>,
    },
    Update {
        result_id: Option<String>,
        task_id: String,
        text: Option<String>,
        status: Option<RetainedTaskStatus>,
    },
}

impl RetainedTaskOperation {
    fn result_id(&self) -> Option<&str> {
        match self {
            Self::Create { result_id, .. } => Some(result_id.as_str()),
            Self::Update { result_id, .. } => result_id.as_deref(),
        }
    }

    fn payload_bytes(&self) -> usize {
        match self {
            Self::Create {
                result_id,
                fallback_text,
            } => result_id
                .len()
                .saturating_add(fallback_text.as_ref().map_or(0, String::len)),
            Self::Update {
                result_id,
                task_id,
                text,
                ..
            } => result_id
                .as_ref()
                .map_or(0, String::len)
                .saturating_add(task_id.len())
                .saturating_add(text.as_ref().map_or(0, String::len)),
        }
    }
}

#[derive(Clone)]
enum RetainedPlanEvent {
    UserTurn,
    TodoWrite(Vec<SessionPlanStep>),
    TaskOperation(usize),
}

impl RetainedPlanEvent {
    fn payload_bytes(&self) -> usize {
        match self {
            Self::UserTurn | Self::TaskOperation(_) => std::mem::size_of::<usize>(),
            Self::TodoWrite(steps) => steps
                .iter()
                .map(|step| step.text.len().saturating_add(1))
                .fold(0usize, usize::saturating_add),
        }
    }
}

#[derive(Clone, Copy)]
enum RetainedTaskStatus {
    Deleted,
    Visible(PlanStepStatus),
}

#[derive(Clone, Default)]
struct RetainedTaskResult {
    failed: bool,
    task_id: Option<String>,
    task_subject: Option<String>,
}

impl RetainedTaskResult {
    fn parse(value: &Value) -> Self {
        let task = value.get("task");
        Self {
            failed: value.get("success").and_then(Value::as_bool) == Some(false),
            task_id: task
                .and_then(|task| task.get("id"))
                .and_then(Value::as_str)
                .map(str::to_string),
            task_subject: task
                .and_then(|task| task.get("subject"))
                .and_then(Value::as_str)
                .and_then(nonempty_string),
        }
    }

    fn payload_bytes(&self) -> usize {
        self.task_id
            .as_ref()
            .map_or(0, String::len)
            .saturating_add(self.task_subject.as_ref().map_or(0, String::len))
            .saturating_add(1)
    }
}

type ResultIdFingerprint = [u64; 2];

#[derive(Default)]
struct PriorResultIds {
    fingerprints: HashSet<ResultIdFingerprint>,
    saturated: bool,
}

impl PriorResultIds {
    fn fingerprint(id: &str) -> ResultIdFingerprint {
        let mut first = std::collections::hash_map::DefaultHasher::new();
        0u8.hash(&mut first);
        id.hash(&mut first);
        let mut second = std::collections::hash_map::DefaultHasher::new();
        1u8.hash(&mut second);
        id.hash(&mut second);
        [first.finish(), second.finish()]
    }

    fn insert(&mut self, id: &str) {
        if self.saturated {
            return;
        }
        let fingerprint = Self::fingerprint(id);
        if self.fingerprints.contains(&fingerprint) {
            return;
        }
        if self.fingerprints.len() >= MAX_PRIOR_RESULT_FINGERPRINTS {
            self.saturated = true;
            return;
        }
        self.fingerprints.insert(fingerprint);
    }

    fn may_contain(&self, id: &str) -> bool {
        self.saturated || self.fingerprints.contains(&Self::fingerprint(id))
    }
}

/// Incremental reducer for a session's pinned plan (`TaskCreate` / `TaskUpdate` / `TodoWrite`).
#[derive(Default)]
pub struct IncrementalSessionPlan {
    latest_todo: Vec<SessionPlanStep>,
    tasks: Vec<ParsedTaskPlanEntry>,
    task_index: HashMap<String, usize>,
    operations: Vec<RetainedTaskOperation>,
    events: Vec<RetainedPlanEvent>,
    results: HashMap<String, RetainedTaskResult>,
    prior_result_ids: PriorResultIds,
}

impl IncrementalSessionPlan {
    pub fn from_values_with(
        values: &[Value],
        is_user_turn: impl Fn(&Value) -> bool,
    ) -> Option<Self> {
        let mut state = Self::default();
        state.apply_values_with(values, is_user_turn)?;
        Some(state)
    }

    pub fn apply_values_with(
        &mut self,
        values: &[Value],
        is_user_turn: impl Fn(&Value) -> bool,
    ) -> Option<()> {
        let mut batch_results = HashMap::new();
        for entry in values {
            if let Some(map) = entry.get("toolUseResults").and_then(Value::as_object) {
                for (id, result) in map {
                    batch_results.insert(id.as_str(), result);
                }
            }
        }

        let operation_start = self.operations.len();
        for entry in values {
            if is_user_turn(entry) {
                self.events.push(RetainedPlanEvent::UserTurn);
                continue;
            }
            if entry.get("type").and_then(Value::as_str) != Some("assistant") {
                continue;
            }
            let Some(blocks) = entry
                .get("message")
                .and_then(|message| message.get("content"))
                .and_then(Value::as_array)
            else {
                continue;
            };
            for block in blocks {
                if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                    continue;
                }
                match block.get("name").and_then(Value::as_str) {
                    Some("TodoWrite") => {
                        if let Some(steps) = parse_todo_write_steps(block) {
                            self.events.push(RetainedPlanEvent::TodoWrite(steps));
                        }
                    }
                    Some("TaskCreate") => {
                        let Some(result_id) =
                            block.get("id").and_then(Value::as_str).map(str::to_string)
                        else {
                            continue;
                        };
                        let Some(input) = block.get("input") else {
                            continue;
                        };
                        let operation_index = self.operations.len();
                        self.operations.push(RetainedTaskOperation::Create {
                            result_id,
                            fallback_text: task_text_from_input(input),
                        });
                        self.events
                            .push(RetainedPlanEvent::TaskOperation(operation_index));
                    }
                    Some("TaskUpdate") => {
                        let Some(input) = block.get("input") else {
                            continue;
                        };
                        let Some(task_id) = input
                            .get("taskId")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                        else {
                            continue;
                        };
                        let status = input.get("status").and_then(Value::as_str).map(|status| {
                            if status == "deleted" {
                                RetainedTaskStatus::Deleted
                            } else {
                                RetainedTaskStatus::Visible(plan_step_status(Some(status)))
                            }
                        });
                        let operation_index = self.operations.len();
                        self.operations.push(RetainedTaskOperation::Update {
                            result_id: block.get("id").and_then(Value::as_str).map(str::to_string),
                            task_id,
                            text: task_text_from_input(input),
                            status,
                        });
                        self.events
                            .push(RetainedPlanEvent::TaskOperation(operation_index));
                    }
                    _ => {}
                }
            }
        }

        let retained_todo_steps = self
            .events
            .iter()
            .filter_map(|event| match event {
                RetainedPlanEvent::TodoWrite(steps) => Some(steps.len()),
                _ => None,
            })
            .fold(0usize, usize::saturating_add);
        if self.operations.len() > MAX_INCREMENTAL_PLAN_ITEMS
            || self.events.len() > MAX_INCREMENTAL_PLAN_ITEMS
            || retained_todo_steps > MAX_INCREMENTAL_PLAN_ITEMS
        {
            return None;
        }

        for operation in &self.operations[operation_start..] {
            if let Some(id) = operation.result_id() {
                if !self.results.contains_key(id)
                    && !batch_results.contains_key(id)
                    && self.prior_result_ids.may_contain(id)
                {
                    return None;
                }
            }
        }

        let referenced_ids: HashSet<_> = self
            .operations
            .iter()
            .filter_map(RetainedTaskOperation::result_id)
            .collect();
        for (id, result) in batch_results {
            if referenced_ids.contains(id) {
                self.results
                    .insert(id.to_string(), RetainedTaskResult::parse(result));
            } else {
                self.prior_result_ids.insert(id);
            }
        }
        self.results
            .retain(|id, _| referenced_ids.contains(id.as_str()));
        if self.results.len() > MAX_INCREMENTAL_PLAN_ITEMS {
            return None;
        }

        self.replay_retained()?;
        (self.tasks.len() <= MAX_INCREMENTAL_PLAN_ITEMS).then_some(())
    }

    fn replay_retained(&mut self) -> Option<()> {
        self.latest_todo.clear();
        self.tasks.clear();
        self.task_index.clear();
        for event in &self.events {
            match event {
                RetainedPlanEvent::UserTurn => {
                    if session_plan_is_complete(&self.tasks, &self.latest_todo) {
                        self.latest_todo.clear();
                        self.tasks.clear();
                        self.task_index.clear();
                    }
                }
                RetainedPlanEvent::TodoWrite(steps) => self.latest_todo.clone_from(steps),
                RetainedPlanEvent::TaskOperation(operation_index) => {
                    let operation = self.operations.get(*operation_index)?;
                    let result = operation.result_id().and_then(|id| self.results.get(id));
                    match operation {
                        RetainedTaskOperation::Create { fallback_text, .. } => {
                            let Some(result) = result else {
                                continue;
                            };
                            let Some(id) = result.task_id.clone() else {
                                continue;
                            };
                            let Some(text) = result
                                .task_subject
                                .clone()
                                .or_else(|| fallback_text.clone())
                            else {
                                continue;
                            };
                            let index = self.tasks.len();
                            self.task_index.insert(id.clone(), index);
                            self.tasks.push(ParsedTaskPlanEntry {
                                id,
                                text,
                                status: PlanStepStatus::Pending,
                                deleted: false,
                            });
                        }
                        RetainedTaskOperation::Update {
                            task_id,
                            text,
                            status,
                            ..
                        } => {
                            if result.is_some_and(|result| result.failed) {
                                continue;
                            }
                            if matches!(status, Some(RetainedTaskStatus::Deleted)) {
                                if let Some(index) = self.task_index.get(task_id).copied() {
                                    self.tasks[index].deleted = true;
                                }
                                continue;
                            }
                            let index = match self.task_index.get(task_id).copied() {
                                Some(index) => index,
                                None => {
                                    let Some(text) = text.clone() else {
                                        continue;
                                    };
                                    let index = self.tasks.len();
                                    self.task_index.insert(task_id.clone(), index);
                                    self.tasks.push(ParsedTaskPlanEntry {
                                        id: task_id.clone(),
                                        text,
                                        status: PlanStepStatus::Pending,
                                        deleted: false,
                                    });
                                    index
                                }
                            };
                            if let Some(text) = text.clone() {
                                self.tasks[index].text = text;
                            }
                            if let Some(RetainedTaskStatus::Visible(status)) = status {
                                self.tasks[index].status = *status;
                            }
                        }
                    }
                }
            }
        }
        Some(())
    }

    pub fn projection(&self) -> Vec<SessionPlanStep> {
        project_visible_steps(&self.tasks, &self.latest_todo)
    }

    pub fn operation_count(&self) -> usize {
        self.operations.len()
    }

    pub fn result_count(&self) -> usize {
        self.results.len()
    }

    pub fn has_result(&self, id: &str) -> bool {
        self.results.contains_key(id)
    }

    pub fn prior_fingerprint_count(&self) -> usize {
        self.prior_result_ids.fingerprints.len()
    }

    pub fn may_contain_prior_result(&self, id: &str) -> bool {
        self.prior_result_ids.may_contain(id)
    }

    pub fn record_prior_result_id(&mut self, id: &str) {
        self.prior_result_ids.insert(id);
    }

    pub fn retained_work_units(&self) -> usize {
        self.operations.len() + self.events.len() + self.results.len() + self.tasks.len()
    }

    pub fn projection_work_units(&self) -> usize {
        self.tasks.len() + self.latest_todo.len() + self.operations.len() + self.events.len()
    }

    pub fn estimated_bytes(&self) -> usize {
        self.latest_todo
            .iter()
            .map(|step| step.text.len())
            .sum::<usize>()
            .saturating_add(
                self.tasks
                    .iter()
                    .map(|task| task.id.len().saturating_add(task.text.len()))
                    .sum(),
            )
            .saturating_add(self.task_index.keys().map(String::len).sum())
            .saturating_add(
                self.operations
                    .iter()
                    .map(RetainedTaskOperation::payload_bytes)
                    .sum(),
            )
            .saturating_add(
                self.events
                    .iter()
                    .map(RetainedPlanEvent::payload_bytes)
                    .sum(),
            )
            .saturating_add(
                self.results
                    .iter()
                    .map(|(id, result)| id.len().saturating_add(result.payload_bytes()))
                    .sum(),
            )
            .saturating_add(
                self.prior_result_ids
                    .fingerprints
                    .len()
                    .saturating_mul(std::mem::size_of::<ResultIdFingerprint>()),
            )
    }
}

/// Batch projection over a complete slice of transcript JSON values.
pub fn project_session_plan_values_with(
    values: &[Value],
    is_user_turn: impl Fn(&Value) -> bool,
) -> Vec<SessionPlanStep> {
    let results: HashMap<&str, RetainedTaskResult> = values
        .iter()
        .filter_map(|entry| entry.get("toolUseResults").and_then(Value::as_object))
        .flat_map(|map| {
            map.iter()
                .map(|(id, value)| (id.as_str(), RetainedTaskResult::parse(value)))
        })
        .collect();

    let mut latest_todo: Vec<SessionPlanStep> = Vec::new();
    let mut tasks: Vec<ParsedTaskPlanEntry> = Vec::new();
    let mut task_index: HashMap<String, usize> = HashMap::new();

    for entry in values {
        if is_user_turn(entry) {
            if session_plan_is_complete(&tasks, &latest_todo) {
                latest_todo.clear();
                tasks.clear();
                task_index.clear();
            }
            continue;
        }
        if entry.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(blocks) = entry
            .get("message")
            .and_then(|message| message.get("content"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        for block in blocks {
            if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                continue;
            }
            match block.get("name").and_then(Value::as_str) {
                Some("TodoWrite") => {
                    if let Some(steps) = parse_todo_write_steps(block) {
                        latest_todo = steps;
                    }
                }
                Some("TaskCreate") => {
                    let result = block
                        .get("id")
                        .and_then(Value::as_str)
                        .and_then(|id| results.get(id));
                    let Some(input) = block.get("input") else {
                        continue;
                    };
                    let Some(result) = result else {
                        continue;
                    };
                    let Some(id) = result.task_id.clone() else {
                        continue;
                    };
                    let Some(text) = result
                        .task_subject
                        .clone()
                        .or_else(|| task_text_from_input(input))
                    else {
                        continue;
                    };
                    let index = tasks.len();
                    task_index.insert(id.clone(), index);
                    tasks.push(ParsedTaskPlanEntry {
                        id,
                        text,
                        status: PlanStepStatus::Pending,
                        deleted: false,
                    });
                }
                Some("TaskUpdate") => {
                    let result = block
                        .get("id")
                        .and_then(Value::as_str)
                        .and_then(|id| results.get(id));
                    if result.is_some_and(|result| result.failed) {
                        continue;
                    }
                    let Some(input) = block.get("input") else {
                        continue;
                    };
                    let Some(task_id) = input.get("taskId").and_then(Value::as_str) else {
                        continue;
                    };
                    let status = input.get("status").and_then(Value::as_str);
                    if status == Some("deleted") {
                        if let Some(index) = task_index.get(task_id).copied() {
                            tasks[index].deleted = true;
                        }
                        continue;
                    }
                    let index = match task_index.get(task_id).copied() {
                        Some(index) => index,
                        None => {
                            let Some(text) = task_text_from_input(input) else {
                                continue;
                            };
                            let index = tasks.len();
                            task_index.insert(task_id.to_string(), index);
                            tasks.push(ParsedTaskPlanEntry {
                                id: task_id.to_string(),
                                text,
                                status: PlanStepStatus::Pending,
                                deleted: false,
                            });
                            index
                        }
                    };
                    if let Some(text) = task_text_from_input(input) {
                        tasks[index].text = text;
                    }
                    if let Some(status) = status {
                        tasks[index].status = plan_step_status(Some(status));
                    }
                }
                _ => {}
            }
        }
    }

    project_visible_steps(&tasks, &latest_todo)
}

/// Cheap pre-filter and JSON parse for transcript lines relevant to plan reduction.
pub fn parse_relevant_transcript_values_with(
    text: &str,
    is_user_turn: impl Fn(&Value) -> bool,
) -> Vec<Value> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty()
                || !(line.contains("TodoWrite")
                    || line.contains("TaskCreate")
                    || line.contains("TaskUpdate")
                    || line.contains("toolUseResults")
                    || line.contains("\"user\""))
            {
                return None;
            }
            let entry = serde_json::from_str::<Value>(line).ok()?;
            let has_task_results = entry
                .get("toolUseResults")
                .and_then(Value::as_object)
                .is_some();
            let has_plan_operation = entry
                .get("message")
                .and_then(|message| message.get("content"))
                .and_then(Value::as_array)
                .is_some_and(|blocks| {
                    blocks.iter().any(|block| {
                        matches!(
                            block.get("name").and_then(Value::as_str),
                            Some("TodoWrite" | "TaskCreate" | "TaskUpdate")
                        )
                    })
                });
            (has_task_results || has_plan_operation || is_user_turn(&entry)).then_some(entry)
        })
        .collect()
}

fn project_visible_steps(
    tasks: &[ParsedTaskPlanEntry],
    latest_todo: &[SessionPlanStep],
) -> Vec<SessionPlanStep> {
    let mut visible: Vec<_> = tasks.iter().filter(|task| !task.deleted).collect();
    if !visible.is_empty() {
        visible.sort_by(|left, right| compare_plan_task_ids(&left.id, &right.id));
        return visible
            .into_iter()
            .map(|task| SessionPlanStep {
                text: task.text.clone(),
                status: task.status,
            })
            .collect();
    }
    latest_todo.to_vec()
}

fn session_plan_is_complete(
    tasks: &[ParsedTaskPlanEntry],
    latest_todo: &[SessionPlanStep],
) -> bool {
    let mut visible_tasks = tasks.iter().filter(|task| !task.deleted);
    if let Some(first) = visible_tasks.next() {
        return first.status == PlanStepStatus::Done
            && visible_tasks.all(|task| task.status == PlanStepStatus::Done);
    }
    !latest_todo.is_empty()
        && latest_todo
            .iter()
            .all(|step| step.status == PlanStepStatus::Done)
}

fn parse_todo_write_steps(block: &Value) -> Option<Vec<SessionPlanStep>> {
    let todos = block
        .get("input")
        .and_then(|input| input.get("todos"))
        .and_then(Value::as_array)?;
    let steps: Vec<SessionPlanStep> = todos
        .iter()
        .filter_map(|todo| {
            let text = todo.get("content").and_then(Value::as_str)?.trim().to_string();
            if text.is_empty() {
                return None;
            }
            Some(SessionPlanStep {
                text,
                status: plan_step_status(todo.get("status").and_then(Value::as_str)),
            })
        })
        .collect();
    (!steps.is_empty()).then_some(steps)
}

fn task_text_from_input(input: &Value) -> Option<String> {
    input
        .get("subject")
        .and_then(Value::as_str)
        .and_then(nonempty_string)
        .or_else(|| {
            input
                .get("description")
                .and_then(Value::as_str)
                .and_then(nonempty_string)
        })
}

fn nonempty_string(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn plan_step_status(status: Option<&str>) -> PlanStepStatus {
    match status {
        Some("completed") => PlanStepStatus::Done,
        Some("in_progress") => PlanStepStatus::Active,
        _ => PlanStepStatus::Pending,
    }
}

fn compare_plan_task_ids(left: &str, right: &str) -> Ordering {
    match (left.parse::<u64>(), right.parse::<u64>()) {
        (Ok(left_num), Ok(right_num)) => left_num.cmp(&right_num),
        _ => left.cmp(right),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn is_user(entry: &Value) -> bool {
        entry.get("type").and_then(Value::as_str) == Some("user")
            && entry
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
    }

    #[test]
    fn incremental_and_batch_plan_reducers_agree_across_generations() {
        let entries = vec![
            json!({
                "type": "assistant",
                "message": {"content": [{"type": "tool_use", "id": "t1", "name": "TaskCreate", "input": {"subject": "First"}}]}
            }),
            json!({
                "type": "user",
                "toolUseResults": {"t1": {"task": {"id": "1", "subject": "First"}}}
            }),
            json!({
                "type": "assistant",
                "message": {"content": [{"type": "tool_use", "id": "t2", "name": "TaskUpdate", "input": {"taskId": "1", "status": "completed"}}]}
            }),
            json!({"type": "user", "message": {"content": "next turn"}}),
            json!({
                "type": "assistant",
                "message": {"content": [{"type": "tool_use", "id": "t3", "name": "TodoWrite", "input": {"todos": [{"content": "Fresh", "status": "in_progress"}]}}]}
            }),
        ];

        let batch = project_session_plan_values_with(&entries, is_user);
        let mut inc = IncrementalSessionPlan::default();
        for chunk in entries.chunks(2) {
            inc.apply_values_with(chunk, is_user).unwrap();
        }
        assert_eq!(inc.projection(), batch);
        assert_eq!(
            batch,
            vec![SessionPlanStep {
                text: "Fresh".into(),
                status: PlanStepStatus::Active,
            }]
        );
    }
}
