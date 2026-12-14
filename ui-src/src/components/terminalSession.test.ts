import { expect, it } from "vitest";
import { TerminalSession } from "./terminalSession";
it("locks stdin until both operator consent and server grant, relocks on disconnect", () => {
  const sent: (string | Uint8Array)[] = [];
  const session = new TerminalSession((data) => sent.push(data));
  session.input("x");
  expect(sent).toHaveLength(0);
  session.consent(true);
  session.input("x");
  expect(sent).toHaveLength(0);
  session.mode(true);
  session.input("x");
  expect(sent).toHaveLength(1);
  session.disconnected();
  session.input("x");
  expect(sent).toHaveLength(1);
  session.mode(true);
  session.input("x");
  expect(sent).toHaveLength(1);
});
it("forwards bounded resize and ignores invalid dimensions", () => {
  const sent: (string | Uint8Array)[] = [];
  const session = new TerminalSession((data) => sent.push(data));
  session.resize(80, 24);
  session.resize(0, 24);
  session.resize(81.5, 24);
  expect(sent).toEqual([
    JSON.stringify({ type: "resize", cols: 80, rows: 24 }),
  ]);
});
