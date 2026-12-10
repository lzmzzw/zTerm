// Author: Liz
import { act } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { renderTestUi } from "../test/harness";
import { ErrorBoundary } from "./ErrorBoundary";

function Boom({ shouldThrow }: { shouldThrow: boolean }) {
  if (shouldThrow) {
    throw new Error("模拟组件崩溃");
  }
  return <div>正常内容</div>;
}

describe("ErrorBoundary", () => {
  afterEach(() => {
    document.body.innerHTML = "";
    vi.restoreAllMocks();
  });

  it("isolates render errors and recovers when reset is clicked", () => {
    const consoleSpy = vi.spyOn(console, "error").mockImplementation(() => undefined);
    let shouldThrow = true;
    const renderTree = () => (
      <ErrorBoundary fallbackTitle="测试边界">
        <Boom shouldThrow={shouldThrow} />
      </ErrorBoundary>
    );
    const view = renderTestUi(renderTree());

    const alert = view.container.querySelector('[role="alert"]');
    expect(alert?.textContent).toContain("测试边界");
    expect(alert?.textContent).toContain("模拟组件崩溃");

    shouldThrow = false;
    view.rerender(renderTree());

    const button = view.container.querySelector("button");
    expect(button?.textContent).toBe("重试渲染");
    act(() => {
      button?.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });

    expect(view.container.textContent).toContain("正常内容");
    view.unmount();
    consoleSpy.mockRestore();
  });
});
