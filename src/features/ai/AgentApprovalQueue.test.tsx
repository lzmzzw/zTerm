// Author: Liz
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, expect, it, vi } from "vitest";

import { AgentApprovalQueue } from "./AgentApprovalQueue";
import type { McpToolPendingInvocation } from "./mcpStore";

function request(id: string, protocol = "ssh"): McpToolPendingInvocation {
  return {
    id, tool_id: "sessions.save", tool_title: "保存连接", risk_level: "medium",
    arguments_summary: "draft={9 项}", requires_confirmation: true, requires_secret_input: true,
    secret_input_label: `${protocol.toUpperCase()} 登录密码`,
    connection_context: { session_name: `连接 ${id}`, protocol, host: `${id}.example.test`, port: protocol === "ssh" ? 22 : 3389, username: `user-${id}`, group_name: "测试分组", operation: "create" },
    status: "pending",
  };
}

const cleanup: (() => void)[] = [];
afterEach(() => cleanup.splice(0).forEach((fn) => fn()));

function render(items: McpToolPendingInvocation[], onConfirmTool = vi.fn()) {
  const container = document.createElement("div");
  document.body.appendChild(container);
  const root = createRoot(container);
  const update = (pendingInvocations: McpToolPendingInvocation[]) => act(() => root.render(<AgentApprovalQueue pendingInvocations={pendingInvocations} onConfirmTool={onConfirmTool} />));
  update(items);
  cleanup.push(() => { act(() => root.unmount()); container.remove(); });
  const input = () => container.querySelector<HTMLInputElement>("input")!;
  return {
    container, update, input,
    fill(value: string) {
      act(() => {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input(), value);
        input().dispatchEvent(new Event("input", { bubbles: true }));
      });
    },
    select(index: number) { act(() => container.querySelectorAll<HTMLButtonElement>(".zt-ai-pending-list nav button")[index].click()); },
    approve: () => container.querySelector<HTMLButtonElement>(".zt-ai-tool-actions button")!,
    reject: () => container.querySelectorAll<HTMLButtonElement>(".zt-ai-tool-actions button")[1],
  };
}

it("shows the actual connection, protocol, account, group and purpose without opening raw parameters", () => {
  const a = request("first", "rdp");
  a.connection_context!.host = "2001:db8::1";
  a.connection_context!.operation = "update";
  const view = render([a, request("second")]);
  const identity = view.container.querySelector(".zt-ai-connection-identity")!;
  expect(view.container.querySelector(".zt-ai-tool-card header")!.textContent).toContain("连接 first");
  expect(identity.textContent).toContain("[2001:db8::1]:3389");
  expect(identity.textContent).toContain("user-first");
  expect(identity.textContent).toContain("测试分组");
  expect(view.container.querySelector("label")!.textContent).toBe("RDP 登录密码");
  expect(view.container.querySelector<HTMLDetailsElement>(".zt-ai-operation-details")!.open).toBe(false);
  expect(view.approve().textContent).toBe("保存修改");
  expect(view.reject().textContent).toBe("拒绝修改");
  const list = view.container.querySelector(".zt-ai-pending-list")!;
  expect(list.textContent).toContain("user-first@[2001:db8::1]:3389");
  expect(list.textContent).toContain("user-second@second.example.test:22");
  expect(view.container.textContent).not.toContain("验证并连接");
});

it("keeps passwords isolated across switches and out-of-order confirmations", async () => {
  const onConfirm = vi.fn();
  const view = render([request("a"), request("b")], onConfirm);
  view.fill("fixture-a");
  act(() => view.container.querySelector<HTMLButtonElement>('[aria-label="显示密码"]')!.click());
  expect(view.input().type).toBe("text");
  view.select(1);
  expect(view.input().value).toBe("");
  expect(view.input().type).toBe("password");
  expect(view.approve().disabled).toBe(true);
  view.fill("fixture-b");
  view.select(0);
  expect(view.input().value).toBe("fixture-a");
  expect(view.input().type).toBe("password");
  view.select(1);
  await act(async () => view.approve().click());
  expect(onConfirm).toHaveBeenNthCalledWith(1, "b", true, { password: "fixture-b" });
  expect(view.input().value).toBe("");
  view.update([request("a")]);
  expect(view.input().value).toBe("fixture-a");
  await act(async () => view.approve().click());
  expect(onConfirm).toHaveBeenNthCalledWith(2, "a", true, { password: "fixture-a" });
  expect(view.input().value).toBe("");
});

it("does not steal the selected request or password when a new request arrives or the list reorders", () => {
  const view = render([request("a"), request("b")]);
  view.select(1);
  view.fill("fixture-b");
  view.update([request("c"), request("b"), request("a")]);
  expect(view.container.querySelector(".zt-ai-tool-card header")!.textContent).toContain("连接 b");
  expect(view.input().value).toBe("fixture-b");
  expect(view.container.querySelector('[aria-current="true"]')!.textContent).toContain("连接 b");
});

it("rejects only the selected connection, never sends its typed password and leaves the other draft intact", async () => {
  const onConfirm = vi.fn();
  const view = render([request("a"), request("b")], onConfirm);
  view.fill("fixture-a");
  view.select(1);
  view.fill("fixture-b");
  await act(async () => view.reject().click());
  expect(onConfirm).toHaveBeenCalledWith("b", false, undefined);
  expect(view.input().value).toBe("");
  view.update([request("a")]);
  expect(view.input().value).toBe("fixture-a");
});

it("clears a removed request even if its ID later reappears", () => {
  const view = render([request("a"), request("b")]);
  view.fill("fixture-a");
  view.update([request("b")]);
  view.update([request("a"), request("b")]);
  view.select(0);
  expect(view.input().value).toBe("");
  expect(view.approve().disabled).toBe(true);
});

it("clears secrets and reveal state when the same request ID acquires a different target", () => {
  const original = request("a");
  const view = render([original]);
  view.fill("fixture-a");
  act(() => view.container.querySelector<HTMLButtonElement>('[aria-label="显示密码"]')!.click());
  view.update([{ ...original, connection_context: { ...original.connection_context!, username: "different-user" } }]);
  expect(view.input().value).toBe("");
  expect(view.input().type).toBe("password");
  expect(view.approve().disabled).toBe(true);
});

it("keeps an asynchronous error on its original request and clears only that request's secret", async () => {
  let fail!: (reason: Error) => void;
  const onConfirm = vi.fn(() => new Promise<void>((_resolve, reject) => { fail = reject; }));
  const view = render([request("a"), request("b")], onConfirm);
  view.fill("fixture-a");
  act(() => { view.approve().click(); view.approve().click(); });
  expect(onConfirm).toHaveBeenCalledTimes(1);
  view.select(1);
  view.fill("fixture-b");
  await act(async () => fail(new Error("fixture error must not leak")));
  expect(view.container.textContent).not.toContain("操作未完成");
  expect(view.input().value).toBe("fixture-b");
  view.select(0);
  expect(view.container.textContent).toContain("操作未完成，请重新输入密码后重试。");
  expect(view.container.textContent).not.toContain("fixture error");
  expect(view.input().value).toBe("");
  expect(view.approve().disabled).toBe(true);
});

it("prevents password submission without a connection identity but still permits rejection", async () => {
  const onConfirm = vi.fn();
  const view = render([{ ...request("a"), connection_context: null }], onConfirm);
  expect(view.container.textContent).toContain("缺少连接身份");
  expect(view.input().disabled).toBe(true);
  expect(view.approve().disabled).toBe(true);
  await act(async () => view.reject().click());
  expect(onConfirm).toHaveBeenCalledWith("a", false, undefined);
});

it("allows retrying a failed rejection without asking for a password", async () => {
  const onConfirm = vi.fn().mockRejectedValueOnce(new Error("fixture rejection failure")).mockResolvedValueOnce(undefined);
  const view = render([request("a")], onConfirm);
  await act(async () => view.reject().click());
  expect(view.container.textContent).toContain("拒绝未完成，请重试。");
  expect(view.container.textContent).not.toContain("重新输入密码");
  expect(view.reject().disabled).toBe(false);
  await act(async () => view.reject().click());
  expect(onConfirm).toHaveBeenNthCalledWith(2, "a", false, undefined);
});
