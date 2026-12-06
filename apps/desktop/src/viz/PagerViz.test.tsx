import { afterEach, expect, test } from "bun:test";
import { cleanup, fireEvent, render } from "@testing-library/react";

import { PagerViz } from "./PagerViz.js";

// A pager's links: Back, the page numbers (the page shown marked, a gap
// where numbers are left out) and Next; each sets the page param.

afterEach(cleanup);

test("Back, the numbers and Next set the page; the page shown is marked", () => {
  const set: Array<[string, string]> = [];
  const { getByTestId, queryByTestId, getAllByTestId } = render(
    <PagerViz state={{ param: "at", at: 10, pages: 20, total: 400 }} onSetParam={(n, v) => set.push([n, String(v)])} />,
  );
  expect(getAllByTestId(/^viz-pager-page-/).map((b) => b.textContent)).toEqual(["1", "8", "9", "10", "11", "12", "20"]);
  expect(getAllByTestId("viz-pager-gap")).toHaveLength(2);
  expect(getByTestId("viz-pager-page-10").getAttribute("aria-current")).toBe("page");
  fireEvent.click(getByTestId("viz-pager-back"));
  fireEvent.click(getByTestId("viz-pager-page-12"));
  fireEvent.click(getByTestId("viz-pager-next"));
  fireEvent.click(getByTestId("viz-pager-page-10"));
  // Next goes on from the page last asked for (12), not the one still shown.
  expect(set).toEqual([["at", "9"], ["at", "12"], ["at", "13"]]);
  expect(queryByTestId("viz-pager")).not.toBeNull();
});

test("Back is off on the first page and Next on the last; one page draws nothing", () => {
  const { getByTestId, rerender, queryByTestId } = render(<PagerViz state={{ param: "at", at: 1, pages: 3, total: 50 }} />);
  expect((getByTestId("viz-pager-back") as HTMLButtonElement).disabled).toBe(true);
  expect((getByTestId("viz-pager-next") as HTMLButtonElement).disabled).toBe(false);
  rerender(<PagerViz state={{ param: "at", at: 3, pages: 3, total: 50 }} />);
  expect((getByTestId("viz-pager-next") as HTMLButtonElement).disabled).toBe(true);
  rerender(<PagerViz state={{ param: "at", at: 1, pages: 1, total: 5 }} />);
  expect(queryByTestId("viz-pager")).toBeNull();
});

test("past the last page, Back goes to the last and every number to its page", () => {
  const set: string[] = [];
  const { getByTestId } = render(<PagerViz state={{ param: "at", at: 9, pages: 3, total: 50 }} onSetParam={(_n, v) => set.push(String(v))} />);
  fireEvent.click(getByTestId("viz-pager-back"));
  fireEvent.click(getByTestId("viz-pager-page-3"));
  expect(set).toEqual(["3", "3"]);
  expect((getByTestId("viz-pager-next") as HTMLButtonElement).disabled).toBe(true);
});

test("two presses of Next before the page answers go two pages", () => {
  const set: string[] = [];
  const { getByTestId } = render(<PagerViz state={{ param: "at", at: 1, pages: 5, total: 90 }} onSetParam={(_n, v) => set.push(String(v))} />);
  fireEvent.click(getByTestId("viz-pager-next"));
  fireEvent.click(getByTestId("viz-pager-next"));
  expect(set).toEqual(["2", "3"]);
});
