// Author: Liz
import { describe, expect, it } from "vitest";

import { renderTestUi as render } from "../../test/harness";
import { TerminalPlaceholder } from "./TerminalPlaceholder";

describe("TerminalPlaceholder", () => {
  it("describes RDP as an external window without a future-phase promise", () => {
    const view = render(<TerminalPlaceholder mode="rdp" message="172.16.40.198" />);

    expect(view.container.textContent).toContain("RDP 已在外部窗口中打开");
    expect(view.container.textContent).toContain("172.16.40.198");
    expect(view.container.textContent).not.toContain("第二阶段");
    view.unmount();
  });
});
