// Property-based tests covering layout/tree/session/menu/path invariants (PBT-4.4, PBT-7.1..7.3, INV-18..20)
import fc from "fast-check";
import { describe, expect, it } from "vitest";
import { resolveContextMenuPosition } from "../../components/contextMenuPosition";
import { joinRemotePath, parentRemotePath } from "../files/remotePath";
import { buildSessionTreeListItems, buildSessionTreeModel } from "../sessions/sessionTreeModel";
import type { SavedSession, SessionGroup } from "../sessions/types";
import {
  findLeafPane,
  getLeafPaneIdsInVisualOrder,
  getLeafTerminalTabs,
  normalizeTerminalLayoutTabsPaneIds,
  removePane,
  splitPane,
  updateSplitRatio,
} from "./terminalLayoutLayout";
import { useTerminalLayoutStore } from "./terminalLayoutStore";
import type { PaneNode } from "./types";

const VIEWPORT_GUTTER = 8;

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

const arbPaneTree: fc.Arbitrary<PaneNode> = fc.letrec((tie) => ({
  node: fc.oneof(
    { depthSize: "small" },
    fc
      .tuple(
        fc.constantFrom("pane-1", "pane-2", "pane-3"),
        fc.array(fc.constantFrom("pane-1-tab-1", "pane-2-tab-1", "dup"), { minLength: 1, maxLength: 3 }),
      )
      .map(([id, tabs]) => makeLeaf(id, tabs)),
    fc.record({
      kind: fc.constant("split" as const),
      id: fc.stringMatching(/^s-[a-z0-9]{1,6}$/),
      direction: fc.constantFrom("horizontal" as const, "vertical" as const),
      ratio: fc.double({ min: 0.2, max: 0.8, noNaN: true }),
      first: tie("node") as fc.Arbitrary<PaneNode>,
      second: tie("node") as fc.Arbitrary<PaneNode>,
    }),
  ),
})).node;

describe("Frontend Layout, Session Tree, Menu & Path PBT Invariants", () => {
  it("PBT-7.1 / INV-19 / INV-20: normalizes arbitrary trees to globally unique pane & tab IDs with valid active pane and idempotence", () => {
    fc.assert(
      fc.property(arbPaneTree, fc.string(), fc.double(), (root, activeId, wildRatio) => {
        const [norm1] = normalizeTerminalLayoutTabsPaneIds([{ active_pane_id: activeId, root }]);
        const [norm2] = normalizeTerminalLayoutTabsPaneIds([norm1]);
        expect(norm2).toEqual(norm1);

        const leafIds = getLeafPaneIdsInVisualOrder(norm1.root);
        expect(new Set(leafIds).size).toBe(leafIds.length);
        expect(findLeafPane(norm1.root, norm1.active_pane_id)).not.toBeNull();

        const allTabIds: string[] = [];
        for (const id of leafIds) {
          const pane = findLeafPane(norm1.root, id)!;
          const tabs = getLeafTerminalTabs(pane);
          expect(tabs.length).toBeGreaterThanOrEqual(1);
          for (const t of tabs) allTabIds.push(t.id);
        }
        // Global cross-pane tab ID uniqueness (INV-19)
        expect(new Set(allTabIds).size).toBe(allTabIds.length);

        const nonActive = leafIds.find((id) => id !== norm1.active_pane_id);
        if (nonActive) {
          const afterClose = removePane(norm1.root, nonActive)!;
          expect(findLeafPane(afterClose, nonActive)).toBeNull();
          expect(findLeafPane(afterClose, norm1.active_pane_id)).not.toBeNull();
        }

        const split = splitPane(norm1.root, norm1.active_pane_id, "horizontal", makeLeaf("new-pane", ["new-tab"]), wildRatio);
        const updated = updateSplitRatio(split, `split-${norm1.active_pane_id}-new-pane`, wildRatio);
        expect(getLeafPaneIdsInVisualOrder(updated).length).toBe(leafIds.length + 1);
      }),
      { numRuns: 100 },
    );
  });

  it("INV-18 & INV-19: binding a runtime to an emptied split pane materializes a unique tab and never orphans the runtime", () => {
    useTerminalLayoutStore.setState({
      tabs: [
        {
          id: "tab-1",
          title: "Main",
          active_pane_id: "pane-1",
          root: {
            kind: "split",
            id: "split-1",
            direction: "horizontal",
            ratio: 0.5,
            first: makeLeaf("pane-1", ["pane-1-tab-1"]),
            second: makeLeaf("pane-2", ["pane-2-tab-1"]),
          },
          sort_order: 0,
          created_at_ms: 1,
          updated_at_ms: 1,
        },
      ],
      activeTabId: "tab-1",
    });

    useTerminalLayoutStore.getState().movePaneTab("pane-2", "pane-2-tab-1", "pane-1", null);

    // Persisted draft must assign globally unique tab IDs across panes (INV-19)
    const draft = useTerminalLayoutStore.getState().buildActiveTerminalLayoutDraft();
    expect(draft).not.toBeNull();
    const draftPane1 = findLeafPane(draft!.tabs[0].root, "pane-1")!;
    const draftPane2 = findLeafPane(draft!.tabs[0].root, "pane-2")!;
    const draftTabIds = [...getLeafTerminalTabs(draftPane1), ...getLeafTerminalTabs(draftPane2)].map((t) => t.id);
    expect(new Set(draftTabIds).size).toBe(draftTabIds.length);

    // Binding a runtime to emptied pane-2 must succeed without silently dropping it (INV-18)
    useTerminalLayoutStore.getState().setActivePane("pane-2");
    useTerminalLayoutStore.getState().bindRuntimeToPane({
      runtime_session_id: "rt-bound",
      saved_session_id: "sess-1",
      history_scope_kind: "saved_session",
      history_scope_id: "sess-1",
      pane_id: "pane-2",
      title: "Bound",
      kind: "ssh",
      initial_cwd: null,
      cols: 120,
      rows: 32,
    });
    const boundPane2 = findLeafPane(useTerminalLayoutStore.getState().tabs[0].root, "pane-2")!;
    expect(boundPane2.runtime_session_id).toBe("rt-bound");
    expect(getLeafTerminalTabs(boundPane2).length).toBeGreaterThanOrEqual(1);
  });

  it("PBT-7.2: session tree sorts embedded IPv4 addresses numerically and prunes empty groups", () => {
    const arbOctet = fc.integer({ min: 0, max: 255 });
    const arbIp = fc.tuple(arbOctet, arbOctet, arbOctet, arbOctet);
    fc.assert(
      fc.property(arbIp, arbIp, (ipA, ipB) => {
        const mk = (id: string, ip: number[]) =>
          ({ id, name: `srv-${ip.join(".")}`, group_id: "g1" }) as SavedSession;
        const groups = [
          { id: "g1", name: "Prod", parent_id: null, expanded: true, sort_order: 0 },
          { id: "g2", name: "Empty", parent_id: null, expanded: true, sort_order: 1 },
        ] as SessionGroup[];
        const items = buildSessionTreeListItems({
          groups,
          sessions: [mk("b", ipB), mk("a", ipA)],
          hideEmptyGroups: true,
        });
        expect(items.some((i) => i.kind === "group" && i.groupId === "g2")).toBe(false);
        const model = buildSessionTreeModel({
          groups,
          sessions: [mk("b", ipB), mk("a", ipA)],
        });
        const g1Node = model.groups.find((g) => g.group.id === "g1")!;
        const ordered = g1Node.sessions;
        const cmpIp = ipA[0] - ipB[0] || ipA[1] - ipB[1] || ipA[2] - ipB[2] || ipA[3] - ipB[3];
        if (cmpIp < 0) expect(ordered[0].id).toBe("a");
        if (cmpIp > 0) expect(ordered[0].id).toBe("b");
      }),
      { numRuns: 100 },
    );
  });

  it("PBT-7.3: context menu positioning stays clamped within viewport gutter", () => {
    fc.assert(
      fc.property(
        fc.integer({ min: -2000, max: 4000 }),
        fc.integer({ min: -2000, max: 4000 }),
        fc.integer({ min: 0, max: 1200 }),
        fc.integer({ min: 0, max: 1200 }),
        fc.integer({ min: 100, max: 2560 }),
        fc.integer({ min: 100, max: 1440 }),
        (ax, ay, mw, mh, vw, vh) => {
          const { left, top } = resolveContextMenuPosition({
            anchor: { x: ax, y: ay },
            menu: { width: mw, height: mh },
            viewport: { width: vw, height: vh },
          });
          expect(left).toBeGreaterThanOrEqual(VIEWPORT_GUTTER);
          expect(top).toBeGreaterThanOrEqual(VIEWPORT_GUTTER);
          if (mw + 2 * VIEWPORT_GUTTER <= vw) {
            expect(left + mw).toBeLessThanOrEqual(vw - VIEWPORT_GUTTER);
          }
          if (mh + 2 * VIEWPORT_GUTTER <= vh) {
            expect(top + mh).toBeLessThanOrEqual(vh - VIEWPORT_GUTTER);
          }
        },
      ),
      { numRuns: 150 },
    );
  });

  it("PBT-4.4: parentRemotePath converges to / and joinRemotePath never leaks raw path separators", () => {
    fc.assert(
      fc.property(
        fc.array(fc.stringMatching(/^[a-zA-Z0-9._-]{1,12}$/), { minLength: 0, maxLength: 6 }),
        (segments) => {
          let cur = `/${segments.join("/")}`;
          for (let i = 0; i <= segments.length + 2; i += 1) {
            cur = parentRemotePath(cur);
          }
          expect(cur).toBe("/");
          if (segments.length > 0) {
            const joined = joinRemotePath("/base", segments.join("/"));
            expect(joined).toBe(`/base/${segments[segments.length - 1]}`);
          }
        },
      ),
      { numRuns: 100 },
    );
  });
});
