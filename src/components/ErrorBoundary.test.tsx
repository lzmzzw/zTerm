// Author: Liz
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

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
    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);
    let shouldThrow = true;

    act(() => {
      root.render(
        <ErrorBoundary fallbackTitle="测试边界">
          <Boom shouldThrow={shouldThrow} />
        </ErrorBoundary>,
      );
    });

    const alert = container.querySelector('[role="alert"]');
    expect(alert?.textContent).toContain("测试边界");
    expect(alert?.textContent).toContain("模拟组件崩溃");

    shouldThrow = false;
    act(() => {
      root.render(
        <ErrorBoundary fallbackTitle="测试边界">
          <Boom shouldThrow={shouldThrow} />
        </ErrorBoundary>,
      );
    });

    const button = container.querySelector("button");
    expect(button?.textContent).toBe("重试渲染");
    act(() => {
      button?.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });

    expect(container.textContent).toContain("正常内容");
    act(() => root.unmount());
    consoleSpy.mockRestore();
  });
});
