// Author: Liz
import fc from "fast-check";
import { describe, expect, it } from "vitest";

import type { TransferEndpoint, TransferStatus, TransferTask } from "./fileTypes";
import { resolveFileDragDropEvent } from "./fileDragDropModel";
import { endpointTargetPath, parentEndpointPath } from "./fileTransferPaths";
import { joinRemotePath, parentRemotePath, remoteFileName } from "./remotePath";
import { groupTransferTasks } from "./transferTaskGroups";
import {
  mergeTransferTaskList,
  newerTransferTask,
  upsertTransferTaskSnapshot,
} from "./transferTaskSnapshots";

const transferStatusArb: fc.Arbitrary<TransferStatus> = fc.constantFrom(
  "queued",
  "running",
  "paused",
  "done",
  "failed",
  "cancelled",
);

const terminalStatuses = new Set<TransferStatus>(["done", "failed", "cancelled"]);

function makeTask(id: string, overrides: Partial<TransferTask> = {}): TransferTask {
  return {
    id,
    saved_session_id: "sess-1",
    direction: "upload",
    local_path: "C:\\tmp\\file.bin",
    remote_path: "/tmp/file.bin",
    kind: "file",
    conflict_policy: "overwrite",
    status: "running",
    transferred_bytes: 0,
    total_bytes: 100,
    error_message: null,
    created_at_ms: 1000,
    updated_at_ms: 1000,
    task_origin: "file_transfer",
    group_id: null,
    group_name: null,
    ...overrides,
  };
}

describe("Wave 4 PBT: file transfer snapshots, grouping, paths & drag-drop", () => {
  it("PBT-4.3: newerTransferTask never regresses timestamp or terminal status at equal timestamps", () => {
    fc.assert(
      fc.property(
        fc.integer({ min: 0, max: 10_000 }),
        fc.integer({ min: 0, max: 10_000 }),
        transferStatusArb,
        transferStatusArb,
        (t1, t2, s1, s2) => {
          const current = makeTask("t-1", { updated_at_ms: t1, status: s1 });
          const incoming = makeTask("t-1", { updated_at_ms: t2, status: s2 });
          const chosen = newerTransferTask(current, incoming);

          expect(chosen.updated_at_ms).toBe(Math.max(t1, t2));
          if (t1 === t2 && terminalStatuses.has(s1) && !terminalStatuses.has(s2)) {
            expect(chosen).toBe(current);
          }
          if (t2 < t1) {
            expect(chosen).toBe(current);
          }
        },
      ),
      { numRuns: 150 },
    );
  });

  it("PBT-4.3: upsertTransferTaskSnapshot preserves reference on stale update and never duplicates IDs", () => {
    fc.assert(
      fc.property(
        fc.array(
          fc.record({
            id: fc.constantFrom("a", "b", "c", "d", "e"),
            updated_at_ms: fc.integer({ min: 0, max: 500 }),
            status: transferStatusArb,
            transferred_bytes: fc.integer({ min: 0, max: 1000 }),
          }),
          { minLength: 1, maxLength: 25 },
        ),
        (updates) => {
          let list: TransferTask[] = [];
          for (const u of updates) {
            const incoming = makeTask(u.id, {
              updated_at_ms: u.updated_at_ms,
              status: u.status,
              transferred_bytes: u.transferred_bytes,
            });
            const prev = list.find((t) => t.id === u.id);
            const nextList = upsertTransferTaskSnapshot(list, incoming);
            if (prev && incoming.updated_at_ms < prev.updated_at_ms) {
              expect(nextList).toBe(list);
            }
            const ids = nextList.map((t) => t.id);
            expect(new Set(ids).size).toBe(ids.length);
            list = nextList;
          }
          // mergeTransferTaskList with itself is idempotent.
          const merged = mergeTransferTaskList(list, list);
          expect(merged).toEqual(list);
        },
      ),
      { numRuns: 100 },
    );
  });

  it("PBT-4.3: groupTransferTasks conserves exact task count and total bytes", () => {
    fc.assert(
      fc.property(
        fc.array(
          fc.record({
            group_id: fc.option(fc.constantFrom("g1", "g2", "g3", "  "), { nil: null }),
            group_name: fc.option(fc.constantFrom("Upload A", "Download B", ""), { nil: null }),
            total_bytes: fc.integer({ min: 0, max: 100_000 }),
          }),
          { minLength: 0, maxLength: 30 },
        ),
        (specs) => {
          const tasks = specs.map((spec, idx) =>
            makeTask(`task-${idx}`, {
              group_id: spec.group_id,
              group_name: spec.group_name,
              total_bytes: spec.total_bytes,
            }),
          );
          const groups = groupTransferTasks(tasks);
          const flattened = groups.flatMap((group) => group.tasks);

          expect(flattened.length).toBe(tasks.length);
          const sumInput = tasks.reduce((acc, task) => acc + task.total_bytes, 0);
          const sumGrouped = flattened.reduce((acc, task) => acc + task.total_bytes, 0);
          expect(sumGrouped).toBe(sumInput);

          // Every non-null group ID appears at most once as a group header.
          const nonNullGroupIds = groups.map((g) => g.id).filter((id): id is string => id !== null);
          expect(new Set(nonNullGroupIds).size).toBe(nonNullGroupIds.length);
        },
      ),
      { numRuns: 100 },
    );
  });

  it("PBT-4.4: parentEndpointPath on Windows paths converges to drive root X:\\ and preserves drive letter", () => {
    const driveArb = fc.constantFrom("C", "D", "E", "F", "Z");
    const segArb = fc.stringMatching(/^[A-Za-z0-9._-]{1,12}$/);
    fc.assert(
      fc.property(driveArb, fc.array(segArb, { minLength: 0, maxLength: 6 }), fc.constantFrom("\\", "/"), (drive, segments, sep) => {
        const startPath = segments.length === 0 ? `${drive}:${sep}` : `${drive}:${sep}${segments.join(sep)}`;
        let current = startPath;
        for (let step = 0; step <= segments.length + 2; step += 1) {
          const endpoint: TransferEndpoint = { kind: "local", saved_session_id: null, path: current };
          const next = parentEndpointPath(endpoint);
          expect(next.slice(0, 2).toUpperCase()).toBe(`${drive}:`);
          current = next;
        }
        // Converged fixed point at drive root.
        expect(current.toUpperCase()).toBe(`${drive}:${sep}`.toUpperCase());
        expect(parentEndpointPath({ kind: "local", saved_session_id: null, path: current })).toBe(current);
      }),
      { numRuns: 120 },
    );
  });

  it("PBT-4.4: parentRemotePath & joinRemotePath always produce normalized POSIX paths converging to '/'", () => {
    const segArb = fc.stringMatching(/^[A-Za-z0-9._-]{1,12}$/);
    fc.assert(
      fc.property(fc.array(segArb, { minLength: 0, maxLength: 6 }), segArb, (segments, leaf) => {
        let current = segments.length === 0 ? "/" : `/${segments.join("/")}`;
        const joined = joinRemotePath(current, leaf);
        expect(joined.startsWith("/")).toBe(true);
        expect(joined.includes("//")).toBe(false);
        expect(remoteFileName(joined)).toBe(leaf);

        const target = endpointTargetPath(
          { kind: "saved_session", saved_session_id: "s1", path: current },
          `C:\\src\\${leaf}`,
        );
        expect(target).toBe(joined);

        for (let step = 0; step <= segments.length + 2; step += 1) {
          current = parentRemotePath(current);
          expect(current.startsWith("/")).toBe(true);
        }
        expect(current).toBe("/");
        expect(parentRemotePath("/")).toBe("/");
      }),
      { numRuns: 120 },
    );
  });

  it("PBT-4.4: resolveFileDragDropEvent enforces drop-zone containment and filters blank paths", () => {
    const zone = {
      getBoundingClientRect: () => ({ left: 100, top: 50, right: 300, bottom: 250 }),
    } as unknown as HTMLElement;

    fc.assert(
      fc.property(
        fc.integer({ min: -50, max: 400 }),
        fc.integer({ min: -50, max: 400 }),
        fc.array(fc.constantFrom("C:\\a.txt", "   ", "/tmp/b.log", ""), { minLength: 0, maxLength: 6 }),
        (x, y, rawPaths) => {
          const inside = x >= 100 && x <= 300 && y >= 50 && y <= 250;
          const hover = resolveFileDragDropEvent({ type: "over", position: { x, y } }, zone);
          expect(hover).toEqual({ kind: "hover", active: inside });

          const drop = resolveFileDragDropEvent({ type: "drop", position: { x, y }, paths: rawPaths }, zone);
          const nonBlank = rawPaths.filter((p) => p.trim());
          if (!inside || nonBlank.length === 0) {
            expect(drop).toEqual({ kind: "ignore" });
          } else {
            expect(drop).toEqual({ kind: "upload", paths: nonBlank });
          }

          expect(resolveFileDragDropEvent({ type: "leave" }, zone)).toEqual({ kind: "clear" });
        },
      ),
      { numRuns: 100 },
    );
  });
});
