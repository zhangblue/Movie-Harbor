import "@testing-library/jest-dom/vitest";
import { cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { pageCount, PaginationControls } from "./index";

// 每个用例结束后卸载分页按钮，隔离可访问名称查询。
afterEach(cleanup);

// 验证空列表保留第一页，整页与不足一页的尾批按相同规则计数。
it("counts pages including empty and partial results", () => {
  expect(pageCount(0, 20)).toBe(1);
  expect(pageCount(40, 20)).toBe(2);
  expect(pageCount(41, 20)).toBe(3);
});

// 验证共享控件转发相邻页和跨窗口跳转，省略号仅供视觉提示。
it("highlights the current page and forwards adjacent and numbered selections", async () => {
  const user = userEvent.setup();
  const onPage = vi.fn();
  render(<PaginationControls page={6} totalPages={12} disabled={false} onPage={onPage} />);
  expect(screen.getByRole("button", { current: "page" })).toHaveAccessibleName("第 6 页");
  for (const gap of screen.getAllByText("…")) expect(gap).toHaveAttribute("aria-hidden", "true");
  await user.click(screen.getByRole("button", { name: "上一页" }));
  await user.click(screen.getByRole("button", { name: "下一页" }));
  await user.click(screen.getByRole("button", { name: "第 12 页" }));
  expect(onPage.mock.calls).toEqual([[5], [7], [12]]);
});

// 验证只有一页时两个方向均无法越界。
it("disables both directions on a single page", () => {
  render(<PaginationControls page={1} totalPages={1} disabled={false} onPage={vi.fn()} />);
  expect(screen.getByRole("button", { name: "上一页" })).toBeDisabled();
  expect(screen.getByRole("button", { name: "下一页" })).toBeDisabled();
});
