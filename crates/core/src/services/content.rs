use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::audit::write_audit;
use crate::error::{CoreError, CoreResult};
use crate::services::products::{
    check_product_completeness, get_product, list_subscription_plans_for_product,
    ProductCompletenessWarning,
};
use crate::util::validate::{
    deserialize_patch, nullable_text, require_positive_int, require_text,
};

const PROJECT_ENTITY: &str = "content_project";
const TASK_ENTITY: &str = "content_task";

const PROJECT_STATUSES: &[&str] = &[
    "idea",
    "production",
    "rights_review",
    "sales_prep",
    "published",
    "updating",
    "retired",
];
const RIGHTS_STATUSES: &[&str] = &["未確認", "確認中", "確認済"];
const TASK_STATUSES: &[&str] = &["todo", "doing", "done", "blocked"];
const TASK_PRIORITIES: &[&str] = &["low", "medium", "high"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentProject {
    pub id: i64,
    pub title: String,
    pub status: String,
    pub planned_release_date: Option<String>,
    pub rights_check_status: String,
    pub product_id: Option<i64>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentTask {
    pub id: i64,
    pub project_id: i64,
    pub title: String,
    pub status: String,
    pub priority: String,
    pub due_date: Option<String>,
    pub checklist_ref: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateContentProjectInput {
    pub title: String,
    pub status: Option<String>,
    pub planned_release_date: Option<String>,
    pub rights_check_status: Option<String>,
    pub product_id: Option<i64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateContentProjectInput {
    pub title: Option<String>,
    pub status: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub planned_release_date: Option<Option<String>>,
    pub rights_check_status: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub product_id: Option<Option<i64>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateContentTaskInput {
    #[serde(default)]
    pub project_id: i64,
    pub title: String,
    pub status: Option<String>,
    pub priority: Option<String>,
    pub due_date: Option<String>,
    pub checklist_ref: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateContentTaskInput {
    pub project_id: Option<i64>,
    pub title: Option<String>,
    pub status: Option<String>,
    pub priority: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub due_date: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub checklist_ref: Option<Option<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PreReleaseBlocker {
    #[serde(rename_all = "camelCase")]
    RightsUnconfirmed {
        message: String,
        rights_check_status: String,
    },
    #[serde(rename_all = "camelCase")]
    ProductIncomplete {
        message: String,
        product_id: i64,
        warnings: Vec<ProductCompletenessWarning>,
    },
    #[serde(rename_all = "camelCase")]
    TaskIncomplete {
        message: String,
        tasks: Vec<ContentTask>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreReleaseCheckResult {
    pub project_id: i64,
    pub ready: bool,
    pub blockers: Vec<PreReleaseBlocker>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DeletedProjectSnapshot {
    #[serde(flatten)]
    project: ContentProject,
    tasks: Vec<ContentTask>,
}

pub fn list_content_projects(conn: &Connection) -> CoreResult<Vec<ContentProject>> {
    let mut stmt = conn.prepare(
        "SELECT id, title, status, planned_release_date, rights_check_status, product_id, created_at
         FROM content_projects ORDER BY planned_release_date IS NULL, planned_release_date ASC, id ASC",
    )?;
    let rows = stmt.query_map([], map_project)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn get_content_project(conn: &Connection, id: i64) -> CoreResult<Option<ContentProject>> {
    conn.query_row(
        "SELECT id, title, status, planned_release_date, rights_check_status, product_id, created_at
         FROM content_projects WHERE id = ?1",
        [id],
        map_project,
    )
    .optional()
    .map_err(Into::into)
}

pub fn create_content_project(
    conn: &mut Connection,
    input: CreateContentProjectInput,
    actor: &str,
) -> CoreResult<ContentProject> {
    let title = require_text(Some(&input.title), "title")?;
    let status = match input.status.as_deref() {
        None => "idea".to_string(),
        Some(s) => require_project_status(s)?,
    };
    let planned_release_date = nullable_text(input.planned_release_date.as_deref());
    let rights_check_status = match input.rights_check_status.as_deref() {
        None => "未確認".to_string(),
        Some(s) => require_rights_status(s)?,
    };
    let product_id = match input.product_id {
        Some(pid) => {
            let pid = require_positive_int(pid, "productId")?;
            if get_product(conn, pid)?.is_none() {
                return Err(CoreError::validation(format!("product not found: {pid}")));
            }
            Some(pid)
        }
        None => None,
    };

    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO content_projects (title, status, planned_release_date, rights_check_status, product_id)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            title,
            status,
            planned_release_date,
            rights_check_status,
            product_id
        ],
    )?;
    let id = tx.last_insert_rowid();
    let created = get_content_project(&tx, id)?
        .ok_or_else(|| CoreError::Internal(format!("content project not found: {id}")))?;
    write_audit::<(), _>(
        &tx,
        actor,
        "create",
        PROJECT_ENTITY,
        Some(created.id.to_string()),
        None,
        Some(&created),
    )?;
    tx.commit()?;
    Ok(created)
}

pub fn update_content_project(
    conn: &mut Connection,
    id: i64,
    input: UpdateContentProjectInput,
    actor: &str,
) -> CoreResult<Option<ContentProject>> {
    let Some(before) = get_content_project(conn, id)? else {
        return Ok(None);
    };
    let title = match input.title {
        Some(v) => require_text(Some(&v), "title")?,
        None => before.title.clone(),
    };
    let status = match input.status {
        Some(v) => {
            let next = require_project_status(&v)?;
            if next != before.status {
                assert_status_transition(&before.status, &next)?;
            }
            next
        }
        None => before.status.clone(),
    };
    let planned_release_date = match input.planned_release_date {
        Some(v) => nullable_text(v.as_deref()),
        None => before.planned_release_date.clone(),
    };
    let rights_check_status = match input.rights_check_status {
        Some(v) => require_rights_status(&v)?,
        None => before.rights_check_status.clone(),
    };
    let product_id = match input.product_id {
        Some(Some(pid)) => {
            let pid = require_positive_int(pid, "productId")?;
            if get_product(conn, pid)?.is_none() {
                return Err(CoreError::validation(format!("product not found: {pid}")));
            }
            Some(pid)
        }
        Some(None) => None,
        None => before.product_id,
    };

    let tx = conn.transaction()?;
    tx.execute(
        "UPDATE content_projects SET
           title = ?1, status = ?2, planned_release_date = ?3, rights_check_status = ?4, product_id = ?5
         WHERE id = ?6",
        params![
            title,
            status,
            planned_release_date,
            rights_check_status,
            product_id,
            id
        ],
    )?;
    let after = get_content_project(&tx, id)?
        .ok_or_else(|| CoreError::Internal(format!("content project not found: {id}")))?;
    write_audit(
        &tx,
        actor,
        "update",
        PROJECT_ENTITY,
        Some(id.to_string()),
        Some(&before),
        Some(&after),
    )?;
    tx.commit()?;
    Ok(Some(after))
}

pub fn transition_content_project_status(
    conn: &mut Connection,
    id: i64,
    status: &str,
    actor: &str,
) -> CoreResult<Option<ContentProject>> {
    update_content_project(
        conn,
        id,
        UpdateContentProjectInput {
            status: Some(status.to_string()),
            ..Default::default()
        },
        actor,
    )
}

pub fn update_rights_check_status(
    conn: &mut Connection,
    id: i64,
    rights_check_status: &str,
    actor: &str,
) -> CoreResult<Option<ContentProject>> {
    update_content_project(
        conn,
        id,
        UpdateContentProjectInput {
            rights_check_status: Some(rights_check_status.to_string()),
            ..Default::default()
        },
        actor,
    )
}

pub fn delete_content_project(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    let Some(before) = get_content_project(conn, id)? else {
        return Ok(false);
    };
    let tasks = list_content_tasks_for_project(conn, id)?;
    let snap = DeletedProjectSnapshot {
        project: before,
        tasks,
    };
    let tx = conn.transaction()?;
    write_audit::<_, ()>(
        &tx,
        actor,
        "delete",
        PROJECT_ENTITY,
        Some(id.to_string()),
        Some(&snap),
        None,
    )?;
    tx.execute("DELETE FROM content_projects WHERE id = ?1", [id])?;
    tx.commit()?;
    Ok(true)
}

pub fn list_content_tasks_for_project(
    conn: &Connection,
    project_id: i64,
) -> CoreResult<Vec<ContentTask>> {
    let mut stmt = conn.prepare(
        "SELECT id, project_id, title, status, priority, due_date, checklist_ref
         FROM tasks WHERE project_id = ?1 ORDER BY due_date IS NULL, due_date ASC, id ASC",
    )?;
    let rows = stmt.query_map([project_id], map_task)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn get_content_task(conn: &Connection, id: i64) -> CoreResult<Option<ContentTask>> {
    conn.query_row(
        "SELECT id, project_id, title, status, priority, due_date, checklist_ref
         FROM tasks WHERE id = ?1",
        [id],
        map_task,
    )
    .optional()
    .map_err(Into::into)
}

pub fn create_content_task(
    conn: &mut Connection,
    input: CreateContentTaskInput,
    actor: &str,
) -> CoreResult<ContentTask> {
    let project_id = require_positive_int(input.project_id, "projectId")?;
    if get_content_project(conn, project_id)?.is_none() {
        return Err(CoreError::validation(format!(
            "content project not found: {project_id}"
        )));
    }
    let title = require_text(Some(&input.title), "title")?;
    let status = match input.status.as_deref() {
        None => "todo".to_string(),
        Some(s) => require_task_status(s)?,
    };
    let priority = match input.priority.as_deref() {
        None => "medium".to_string(),
        Some(s) => require_task_priority(s)?,
    };
    let due_date = nullable_text(input.due_date.as_deref());
    let checklist_ref = nullable_text(input.checklist_ref.as_deref());

    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO tasks (project_id, title, status, priority, due_date, checklist_ref)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![project_id, title, status, priority, due_date, checklist_ref],
    )?;
    let id = tx.last_insert_rowid();
    let created = get_content_task(&tx, id)?
        .ok_or_else(|| CoreError::Internal(format!("content task not found: {id}")))?;
    write_audit::<(), _>(
        &tx,
        actor,
        "create",
        TASK_ENTITY,
        Some(created.id.to_string()),
        None,
        Some(&created),
    )?;
    tx.commit()?;
    Ok(created)
}

pub fn update_content_task(
    conn: &mut Connection,
    id: i64,
    input: UpdateContentTaskInput,
    actor: &str,
) -> CoreResult<Option<ContentTask>> {
    let Some(before) = get_content_task(conn, id)? else {
        return Ok(None);
    };
    let project_id = match input.project_id {
        Some(pid) => {
            let pid = require_positive_int(pid, "projectId")?;
            if get_content_project(conn, pid)?.is_none() {
                return Err(CoreError::validation(format!(
                    "content project not found: {pid}"
                )));
            }
            pid
        }
        None => before.project_id,
    };
    let title = match input.title {
        Some(v) => require_text(Some(&v), "title")?,
        None => before.title.clone(),
    };
    let status = match input.status {
        Some(v) => require_task_status(&v)?,
        None => before.status.clone(),
    };
    let priority = match input.priority {
        Some(v) => require_task_priority(&v)?,
        None => before.priority.clone(),
    };
    let due_date = match input.due_date {
        Some(v) => nullable_text(v.as_deref()),
        None => before.due_date.clone(),
    };
    let checklist_ref = match input.checklist_ref {
        Some(v) => nullable_text(v.as_deref()),
        None => before.checklist_ref.clone(),
    };

    let tx = conn.transaction()?;
    tx.execute(
        "UPDATE tasks SET project_id = ?1, title = ?2, status = ?3, priority = ?4, due_date = ?5, checklist_ref = ?6
         WHERE id = ?7",
        params![
            project_id,
            title,
            status,
            priority,
            due_date,
            checklist_ref,
            id
        ],
    )?;
    let after = get_content_task(&tx, id)?
        .ok_or_else(|| CoreError::Internal(format!("content task not found: {id}")))?;
    write_audit(
        &tx,
        actor,
        "update",
        TASK_ENTITY,
        Some(id.to_string()),
        Some(&before),
        Some(&after),
    )?;
    tx.commit()?;
    Ok(Some(after))
}

pub fn update_content_task_status(
    conn: &mut Connection,
    id: i64,
    status: &str,
    actor: &str,
) -> CoreResult<Option<ContentTask>> {
    update_content_task(
        conn,
        id,
        UpdateContentTaskInput {
            status: Some(status.to_string()),
            ..Default::default()
        },
        actor,
    )
}

pub fn delete_content_task(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    let Some(before) = get_content_task(conn, id)? else {
        return Ok(false);
    };
    let tx = conn.transaction()?;
    write_audit::<_, ()>(
        &tx,
        actor,
        "delete",
        TASK_ENTITY,
        Some(id.to_string()),
        Some(&before),
        None,
    )?;
    tx.execute("DELETE FROM tasks WHERE id = ?1", [id])?;
    tx.commit()?;
    Ok(true)
}

pub fn pre_release_check(
    conn: &Connection,
    project_id: i64,
    actor: &str,
) -> CoreResult<Option<PreReleaseCheckResult>> {
    let Some(project) = get_content_project(conn, project_id)? else {
        return Ok(None);
    };
    let mut blockers = Vec::new();
    if project.rights_check_status != "確認済" {
        blockers.push(PreReleaseBlocker::RightsUnconfirmed {
            message: "権利確認が完了していません。".into(),
            rights_check_status: project.rights_check_status.clone(),
        });
    }
    if let Some(pid) = project.product_id {
        if let Some(product) = get_product(conn, pid)? {
            let plans = list_subscription_plans_for_product(conn, product.id)?;
            let comp = check_product_completeness(&product, &plans);
            if !comp.complete {
                blockers.push(PreReleaseBlocker::ProductIncomplete {
                    message: "紐付く商品の掲載項目に不足があります。".into(),
                    product_id: product.id,
                    warnings: comp.warnings,
                });
            }
        }
    }
    let incomplete_tasks: Vec<ContentTask> = list_content_tasks_for_project(conn, project_id)?
        .into_iter()
        .filter(|t| t.status != "done")
        .collect();
    if !incomplete_tasks.is_empty() {
        blockers.push(PreReleaseBlocker::TaskIncomplete {
            message: "未完了タスクがあります。".into(),
            tasks: incomplete_tasks,
        });
    }

    let result = PreReleaseCheckResult {
        project_id,
        ready: blockers.is_empty(),
        blockers,
    };
    write_audit::<(), _>(
        conn,
        actor,
        "pre_release_check",
        PROJECT_ENTITY,
        Some(project_id.to_string()),
        None,
        Some(&result),
    )?;
    Ok(Some(result))
}

fn assert_status_transition(from: &str, to: &str) -> CoreResult<()> {
    let allowed: &[&str] = match from {
        "idea" => &["production"],
        "production" => &["rights_review"],
        "rights_review" => &["sales_prep"],
        "sales_prep" => &["published"],
        "published" => &["updating", "retired"],
        "updating" => &["published", "retired"],
        "retired" => &[],
        _ => &[],
    };
    if !allowed.contains(&to) {
        return Err(CoreError::validation(format!(
            "invalid content project status transition: {from} -> {to}"
        )));
    }
    Ok(())
}

fn require_project_status(v: &str) -> CoreResult<String> {
    if !PROJECT_STATUSES.contains(&v) {
        return Err(CoreError::validation("status is invalid"));
    }
    Ok(v.to_string())
}

fn require_rights_status(v: &str) -> CoreResult<String> {
    if !RIGHTS_STATUSES.contains(&v) {
        return Err(CoreError::validation("rightsCheckStatus is invalid"));
    }
    Ok(v.to_string())
}

fn require_task_status(v: &str) -> CoreResult<String> {
    if !TASK_STATUSES.contains(&v) {
        return Err(CoreError::validation("status is invalid"));
    }
    Ok(v.to_string())
}

fn require_task_priority(v: &str) -> CoreResult<String> {
    if !TASK_PRIORITIES.contains(&v) {
        return Err(CoreError::validation("priority is invalid"));
    }
    Ok(v.to_string())
}

fn map_project(row: &rusqlite::Row<'_>) -> rusqlite::Result<ContentProject> {
    Ok(ContentProject {
        id: row.get(0)?,
        title: row.get(1)?,
        status: row.get(2)?,
        planned_release_date: row.get(3)?,
        rights_check_status: row.get(4)?,
        product_id: row.get(5)?,
        created_at: row.get(6)?,
    })
}

fn map_task(row: &rusqlite::Row<'_>) -> rusqlite::Result<ContentTask> {
    Ok(ContentTask {
        id: row.get(0)?,
        project_id: row.get(1)?,
        title: row.get(2)?,
        status: row.get(3)?,
        priority: row.get(4)?,
        due_date: row.get(5)?,
        checklist_ref: row.get(6)?,
    })
}
