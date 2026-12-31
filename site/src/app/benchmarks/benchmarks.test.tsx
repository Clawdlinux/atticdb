import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it } from "vitest";
import BenchmarksPage from "@/app/benchmarks/page";

beforeAll(() => {
  globalThis.IntersectionObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
    takeRecords() {
      return [];
    }
  } as unknown as typeof IntersectionObserver;
});

afterEach(cleanup);

describe("benchmarks page", () => {
  it("shows the 200-edit result with 1 lit box per edit", () => {
    render(<BenchmarksPage />);
    expect(screen.getByRole("heading", { level: 1 })).toHaveTextContent("200 edits. 0 lost.");
    expect(screen.getByRole("img", { name: /200 lit boxes/ }).children).toHaveLength(200);
  });

  it("states the limits and names no other product", () => {
    const { container } = render(<BenchmarksPage />);
    expect(screen.getByRole("heading", { name: "What it doesn't show" })).toBeInTheDocument();
    expect(container.textContent).toContain("refused about 304 out-of-date edits per run");
    expect(container.textContent).not.toMatch(/mem0|sqlite|redis|valkey|dicedb|zep|letta|supermemory/i);
  });
});
