// Author: Liz
mod common;

use std::sync::Arc;

use zterm_lib::{
    error::AppError,
    models::{
        session::{AuthMode, SavedSession, SavedSessionDraft},
        sftp::{
            TransferConflictPolicy, TransferDirection, TransferEndpoint, TransferKind,
            TransferStatus, TransferTask, TransferTaskOrigin,
        },
    },
    services::transfer_queue::TransferQueue,
    storage::{sessions::save_session, sqlite::SqliteStore, transfers},
};

fn ssh_draft() -> SavedSessionDraft {
    common::ssh_session_draft(
        None,
        "SFTP Test",
        "example.test",
        "ops",
        AuthMode::Password,
        Some("cred-sftp".to_string()),
    )
}

fn queue_fixture() -> (Arc<SqliteStore>, SavedSession, TransferQueue) {
    let store = common::open_memory_store();
    let session = save_session(store.as_ref(), ssh_draft()).expect("session should save");
    let queue = TransferQueue::from_storage(Arc::clone(&store));
    (store, session, queue)
}

fn enqueue_file(
    queue: &TransferQueue,
    session_id: &str,
    direction: TransferDirection,
    policy: TransferConflictPolicy,
    total_bytes: u64,
) -> TransferTask {
    queue
        .enqueue(
            session_id,
            direction,
            "C:/tmp/local.txt",
            "/tmp/remote.txt",
            Some(TransferKind::File),
            policy,
            total_bytes,
        )
        .expect("transfer should enqueue")
}

#[test]
fn transfer_queue_records_progress_failure_and_retry() {
    let (store, session, queue) = queue_fixture();

    let task = enqueue_file(
        &queue,
        &session.id,
        TransferDirection::Upload,
        TransferConflictPolicy::Rename,
        12,
    );
    assert_eq!(task.status, TransferStatus::Queued);
    assert_eq!(task.kind, Some(TransferKind::File));
    assert_eq!(task.conflict_policy, TransferConflictPolicy::Rename);

    let running = queue
        .mark_running(&task.id)
        .expect("transfer should mark running");
    assert_eq!(running.status, TransferStatus::Running);

    let progressed = queue
        .mark_progress(&task.id, 7)
        .expect("transfer should update progress");
    assert_eq!(progressed.transferred_bytes, 7);

    let failed = queue
        .mark_failed(&task.id, "remote write failed")
        .expect("transfer should record failure");
    assert_eq!(failed.status, TransferStatus::Failed);
    assert_eq!(failed.error_message.as_deref(), Some("remote write failed"));

    let retry = queue
        .retry_failed(&task.id)
        .expect("failed transfer should retry");
    assert_eq!(retry.status, TransferStatus::Queued);
    assert_eq!(retry.transferred_bytes, 0);
    assert_eq!(retry.error_message, None);
    assert_eq!(retry.kind, Some(TransferKind::File));
    assert_eq!(retry.conflict_policy, TransferConflictPolicy::Rename);

    let list = transfers::list_transfer_tasks(store.as_ref(), Some(&session.id), 20)
        .expect("transfers should list");
    assert_eq!(list, vec![retry]);
}

#[test]
fn transfer_queue_records_file_transfer_endpoints_without_polluting_sftp_panel_lists() {
    let (store, source_session, queue) = queue_fixture();
    let destination_session = save_session(
        store.as_ref(),
        SavedSessionDraft {
            name: "SFTP Destination".to_string(),
            host: "destination.example.test".to_string(),
            ..ssh_draft()
        },
    )
    .expect("destination session should save");

    let sftp_panel_task = enqueue_file(
        &queue,
        &source_session.id,
        TransferDirection::Upload,
        TransferConflictPolicy::Overwrite,
        10,
    );
    let source_endpoint = TransferEndpoint::saved_session(&source_session.id, "/var/app.log");
    let destination_endpoint =
        TransferEndpoint::saved_session(&destination_session.id, "/backup/app.log");

    let file_transfer_task = queue
        .enqueue_with_endpoints(
            &source_session.id,
            TransferDirection::Upload,
            "/var/app.log",
            "/backup/app.log",
            Some(TransferKind::File),
            TransferConflictPolicy::Rename,
            0,
            TransferTaskOrigin::FileTransfer,
            &source_endpoint,
            &destination_endpoint,
        )
        .expect("file transfer task should enqueue");

    assert_eq!(
        file_transfer_task.task_origin,
        TransferTaskOrigin::FileTransfer
    );
    assert_eq!(file_transfer_task.source_endpoint, source_endpoint);
    assert_eq!(
        file_transfer_task.destination_endpoint,
        destination_endpoint
    );
    assert_eq!(
        file_transfer_task.conflict_policy,
        TransferConflictPolicy::Rename
    );

    let source_sftp_panel_tasks =
        transfers::list_transfer_tasks(store.as_ref(), Some(&source_session.id), 20)
            .expect("source SFTP panel tasks should list");
    assert_eq!(source_sftp_panel_tasks, vec![sftp_panel_task]);

    let destination_sftp_panel_tasks =
        transfers::list_transfer_tasks(store.as_ref(), Some(&destination_session.id), 20)
            .expect("destination SFTP panel tasks should list");
    assert!(destination_sftp_panel_tasks.is_empty());

    let global_tasks = transfers::list_transfer_tasks(store.as_ref(), None, 20)
        .expect("global transfer tasks should list");
    assert!(global_tasks
        .iter()
        .any(|task| task.id == file_transfer_task.id));
    assert!(global_tasks
        .iter()
        .any(|task| task.id == source_sftp_panel_tasks[0].id));
}

#[test]
fn transfer_queue_persists_task_group_metadata() {
    let (_store, session, queue) = queue_fixture();

    let task = queue
        .enqueue_grouped(
            &session.id,
            TransferDirection::Upload,
            "C:/tmp/app.exe",
            "/tmp/release/app.exe",
            Some(TransferKind::File),
            TransferConflictPolicy::Overwrite,
            10,
            Some("group-1"),
            Some("上传 2 个文件"),
        )
        .expect("grouped transfer should enqueue");

    assert_eq!(task.group_id.as_deref(), Some("group-1"));
    assert_eq!(task.group_name.as_deref(), Some("上传 2 个文件"));
    assert_eq!(
        queue.get(&task.id).expect("grouped transfer should read"),
        task
    );
}

#[test]
fn external_file_transfers_stay_in_memory_and_disappear_after_restart() {
    let store = common::open_memory_store();
    let queue = TransferQueue::from_storage(Arc::clone(&store));
    let source_endpoint = TransferEndpoint::local("C:/tmp/local.txt");
    let destination_endpoint =
        TransferEndpoint::saved_session("external:filezilla-1", "/incoming/local.txt");

    let task = queue
        .enqueue_with_endpoints(
            "external:filezilla-1",
            TransferDirection::Upload,
            "C:/tmp/local.txt",
            "/incoming/local.txt",
            Some(TransferKind::File),
            TransferConflictPolicy::Overwrite,
            12,
            TransferTaskOrigin::FileTransfer,
            &source_endpoint,
            &destination_endpoint,
        )
        .expect("transient transfer should enqueue");

    assert_eq!(
        queue.get(&task.id).expect("transient task should exist"),
        task.clone()
    );
    assert_eq!(
        queue.list(None, 20).expect("runtime tasks should list"),
        vec![task.clone()]
    );
    queue
        .register_control(&task.id)
        .expect("transient control should register");
    assert_eq!(
        queue
            .mark_running(&task.id)
            .expect("transient task should run")
            .status,
        TransferStatus::Running
    );
    assert_eq!(
        queue
            .pause(&task.id)
            .expect("transient task should pause")
            .status,
        TransferStatus::Paused
    );
    assert_eq!(
        queue
            .resume(&task.id)
            .expect("transient task should resume")
            .status,
        TransferStatus::Running
    );
    assert_eq!(
        queue
            .mark_progress(&task.id, 7)
            .expect("transient progress should update")
            .transferred_bytes,
        7
    );
    assert_eq!(
        queue
            .mark_failed(&task.id, "temporary failure")
            .expect("transient task should fail")
            .status,
        TransferStatus::Failed
    );
    assert_eq!(
        queue
            .retry_failed(&task.id)
            .expect("transient task should retry")
            .status,
        TransferStatus::Queued
    );
    assert!(transfers::list_transfer_tasks(store.as_ref(), None, 20)
        .expect("persistent tasks should list")
        .is_empty());

    let restarted_queue = TransferQueue::from_storage(Arc::clone(&store));
    assert!(restarted_queue
        .list(None, 20)
        .expect("restarted queue should list")
        .is_empty());
}

#[test]
fn legacy_external_transfer_rows_are_hidden_from_persistent_lists() {
    let store = common::open_memory_store();
    save_session(
        &store,
        SavedSessionDraft {
            id: Some("external:legacy-1".to_string()),
            ..ssh_draft()
        },
    )
    .expect("legacy external session fixture should save");
    transfers::insert_transfer_task(
        &store,
        "external:legacy-1",
        TransferDirection::Upload,
        "C:/tmp/local.txt",
        "/incoming/local.txt",
        Some(TransferKind::File),
        TransferConflictPolicy::Overwrite,
        12,
    )
    .expect("legacy external row should insert");

    assert!(transfers::list_transfer_tasks(&store, None, 20)
        .expect("persistent tasks should list")
        .is_empty());
}

#[test]
fn recursive_directory_delete_requires_explicit_confirmation() {
    let error =
        zterm_lib::services::sftp_service::validate_delete_request("/var/log/app", true, false)
            .expect_err("recursive directory delete should require confirmation");

    assert!(matches!(error, AppError::Validation(message) if message.contains("recursive=true")));
}

#[test]
fn root_destructive_operations_are_rejected() {
    let error = zterm_lib::services::sftp_service::validate_destructive_remote_path("/")
        .expect_err("root destructive operations should be rejected");

    assert!(matches!(error, AppError::Validation(message) if message.contains("根目录")));
}

#[test]
fn unknown_total_download_done_keeps_observed_progress() {
    let (_store, session, queue) = queue_fixture();
    let task = enqueue_file(
        &queue,
        &session.id,
        TransferDirection::Download,
        TransferConflictPolicy::Overwrite,
        0,
    );

    queue
        .mark_progress(&task.id, 9)
        .expect("download should record progress");
    let done = queue.mark_done(&task.id).expect("download should complete");

    assert_eq!(done.total_bytes, 0);
    assert_eq!(done.transferred_bytes, 9);
    assert_eq!(done.status, TransferStatus::Done);
}

#[test]
fn progress_updates_can_set_download_total_when_discovered_later() {
    let (_store, session, queue) = queue_fixture();
    let task = enqueue_file(
        &queue,
        &session.id,
        TransferDirection::Download,
        TransferConflictPolicy::Overwrite,
        0,
    );

    let progressed = queue
        .mark_progress_with_total(&task.id, 4, Some(10))
        .expect("download progress should set discovered total");

    assert_eq!(progressed.transferred_bytes, 4);
    assert_eq!(progressed.total_bytes, 10);
    assert_eq!(progressed.status, TransferStatus::Running);
}

#[test]
fn transfer_queue_pauses_resumes_cancels_and_deletes_tasks() {
    let (store, session, queue) = queue_fixture();
    let task = enqueue_file(
        &queue,
        &session.id,
        TransferDirection::Upload,
        TransferConflictPolicy::Overwrite,
        10,
    );

    queue
        .register_control(&task.id)
        .expect("current runtime control should register");
    let paused_queued = queue
        .pause(&task.id)
        .expect("queued transfer with current control should pause");
    assert_eq!(paused_queued.status, TransferStatus::Paused);
    let resumed_queued = queue
        .resume(&task.id)
        .expect("paused queued transfer should resume");
    assert_eq!(resumed_queued.status, TransferStatus::Running);

    queue
        .mark_running(&task.id)
        .expect("transfer should mark running");
    let paused = queue
        .pause(&task.id)
        .expect("running transfer should pause");
    assert_eq!(paused.status, TransferStatus::Paused);

    let still_paused = queue
        .mark_progress_with_total(&task.id, 4, Some(10))
        .expect("paused transfer should keep progress without resuming");
    assert_eq!(still_paused.transferred_bytes, 4);
    assert_eq!(still_paused.status, TransferStatus::Paused);

    let resumed = queue
        .resume(&task.id)
        .expect("paused transfer should resume");
    assert_eq!(resumed.status, TransferStatus::Running);

    let cancelled = queue
        .cancel(&task.id)
        .expect("running transfer should cancel");
    assert_eq!(cancelled.status, TransferStatus::Cancelled);

    let still_cancelled = queue
        .mark_progress(&task.id, 8)
        .expect("cancelled transfer should not return to running");
    assert_eq!(still_cancelled.status, TransferStatus::Cancelled);

    queue
        .delete(&task.id)
        .expect("cancelled transfer should delete");
    let list = transfers::list_transfer_tasks(store.as_ref(), Some(&session.id), 20)
        .expect("transfers should list after delete");
    assert!(list.is_empty());
}

#[test]
fn transfer_queue_rejects_invalid_control_transitions() {
    let (_store, session, queue) = queue_fixture();
    let task = enqueue_file(
        &queue,
        &session.id,
        TransferDirection::Download,
        TransferConflictPolicy::Overwrite,
        10,
    );

    let resume_error = queue
        .resume(&task.id)
        .expect_err("queued transfer should not resume");
    assert!(matches!(resume_error, AppError::Validation(message) if message.contains("暂停")));

    let pause_error = queue
        .pause(&task.id)
        .expect_err("queued transfer without current control should not pause");
    assert!(matches!(pause_error, AppError::Validation(message) if message.contains("当前运行期")));

    let failed = queue
        .mark_failed(&task.id, "network error")
        .expect("transfer should fail");
    assert_eq!(failed.status, TransferStatus::Failed);

    let cancel_error = queue
        .cancel(&task.id)
        .expect_err("failed transfer should not cancel");
    assert!(matches!(cancel_error, AppError::Validation(message) if message.contains("运行中")));
}
