// Author: Liz
import type { FileEntry, TransferTask } from "../features/files/fileTypes";
import type { SavedSession } from "../features/sessions/types";

export function makeFileEntry(path: string, overrides: Partial<FileEntry> = {}): FileEntry {
  return {
    name: path.split(/[\\/]/).pop() ?? path,
    path,
    kind: "file",
    size: 1,
    modified_at_ms: null,
    permissions: null,
    ...overrides,
  };
}

export function makeTransferTask(overrides: Partial<TransferTask> = {}): TransferTask {
  return {
    id: "task-1",
    saved_session_id: "session-1",
    direction: "upload",
    local_path: "C:/tmp/a.txt",
    remote_path: "/tmp/a.txt",
    kind: "file",
    conflict_policy: "overwrite",
    total_bytes: 100,
    transferred_bytes: 0,
    status: "queued",
    error_message: null,
    created_at_ms: 1,
    updated_at_ms: 2,
    ...overrides,
  };
}

export function makeSavedSession(overrides: Partial<SavedSession> = {}): SavedSession {
  return {
    id: "ssh-1",
    name: "Prod SSH",
    type: "ssh",
    group_id: null,
    host: "prod.example.test",
    port: 22,
    username: "ops",
    auth_mode: "password",
    credential_ref: "cred-1",
    description: null,
    tags: [],
    sort_order: 0,
    created_at_ms: 1,
    updated_at_ms: 1,
    last_used_at_ms: null,
    ssh_options: null,
    rdp_options: null,
    local_options: null,
    ftp_options: null,
    ...overrides,
  };
}

export function createDeferred<T>() {
  let resolve!: (value: T | PromiseLike<T>) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((resolvePromise, rejectPromise) => {
    resolve = resolvePromise;
    reject = rejectPromise;
  });
  return { promise, resolve, reject };
}
