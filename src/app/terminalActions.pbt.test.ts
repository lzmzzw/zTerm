// Property-based & concurrency tests for app-layer terminal actions (INV-21)
import { describe, expect, it, vi } from "vitest";
import type { SavedSession } from "../features/sessions/types";
import type { RuntimeSessionInfo } from "../features/terminal/terminalStore";
import type { PaneNode } from "../features/terminal-layout/types";
import { createTerminalActions } from "./terminalActions";

function makeLeaf(id: string, tabIds: string[]): PaneNode {
  return {
    kind: "leaf",
    id,
    title: id,
    runtime_session_id: null,
    saved_session_id: null,
    active_terminal_tab_id: tabIds[0],
    terminal_tabs: tabIds.map((tid) => ({
      id: tid,
      title: tid,
      runtime_session_id: null,
      saved_session_id: null,
    })),
  };
}

describe("Terminal Actions Concurrency Invariants (INV-21)", () => {
  it("closes superseded backend runtimes when concurrent openSession calls race on the same reusable tab", async () => {
    let resolveFirst!: (runtime: RuntimeSessionInfo) => void;
    let resolveSecond!: (runtime: RuntimeSessionInfo) => void;
    const openTerminal = vi
      .fn<() => Promise<RuntimeSessionInfo>>()
      .mockImplementationOnce(() => new Promise((resolve) => { resolveFirst = resolve; }))
      .mockImplementationOnce(() => new Promise((resolve) => { resolveSecond = resolve; }));
    const closeTerminal = vi.fn().mockResolvedValue(undefined);
    const bindRuntimeToPaneTab = vi.fn();

    const activePaneTab = {
      id: "pane-1-tab-1",
      title: "新建终端",
      runtime_session_id: null,
      saved_session_id: null,
    };
    const actions = createTerminalActions({
      workbenchId: "wb-1",
      workbenchTabId: "tab-1",
      activeTab: {
        id: "tab-1",
        title: "Main",
        active_pane_id: "pane-1",
        root: makeLeaf("pane-1", ["pane-1-tab-1"]),
        sort_order: 0,
        created_at_ms: 1,
        updated_at_ms: 1,
      },
      activePaneTab,
      setTerminalError: vi.fn(),
      addPaneTab: vi.fn(() => activePaneTab),
      bindRuntimeToPaneTab,
      updatePaneTerminalTab: vi.fn(),
      openTerminal,
      openSshContainerTerminal: vi.fn(),
      closeTerminal,
      hasPaneTerminalTab: vi.fn(() => true),
      writeTerminal: vi.fn(),
      activeRuntimeSessionId: null,
    });

    const session = { id: "sess-1", name: "Prod" } as SavedSession;
    const p1 = actions.openSession(session);
    const p2 = actions.openSession(session);

    resolveFirst({
      runtime_session_id: "rt-stale",
      saved_session_id: "sess-1",
      history_scope_kind: "saved_session",
      history_scope_id: "sess-1",
      pane_id: "pane-1",
      title: "Prod",
      kind: "ssh",
      initial_cwd: null,
      cols: 120,
      rows: 32,
    });
    resolveSecond({
      runtime_session_id: "rt-winner",
      saved_session_id: "sess-1",
      history_scope_kind: "saved_session",
      history_scope_id: "sess-1",
      pane_id: "pane-1",
      title: "Prod",
      kind: "ssh",
      initial_cwd: null,
      cols: 120,
      rows: 32,
    });
    await Promise.all([p1, p2]);

    expect(closeTerminal).toHaveBeenCalledWith("rt-stale");
    expect(bindRuntimeToPaneTab).toHaveBeenCalledTimes(1);
    expect(bindRuntimeToPaneTab).toHaveBeenCalledWith(
      "wb-1",
      "tab-1",
      "pane-1",
      "pane-1-tab-1",
      expect.objectContaining({ runtime_session_id: "rt-winner" }),
    );
  });
});
