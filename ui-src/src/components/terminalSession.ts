// Consent is local and ephemeral; the server remains the authority for stdin.
export class TerminalSession {
  private permitted = false;
  private granted = false;
  constructor(private send: (data: string | Uint8Array) => void) {}
  consent(value: boolean) {
    this.permitted = value;
  }
  mode(value: boolean) {
    this.granted = value;
  }
  get writable() {
    return this.permitted && this.granted;
  }
  disconnected() {
    this.permitted = false;
    this.granted = false;
  }
  input(data: string) {
    if (this.writable && data.length <= 4096)
      this.send(new TextEncoder().encode(data));
  }
  resize(cols: number, rows: number) {
    if (
      Number.isInteger(cols) &&
      Number.isInteger(rows) &&
      cols > 0 &&
      rows > 0 &&
      cols <= 500 &&
      rows <= 200
    )
      this.send(JSON.stringify({ type: "resize", cols, rows }));
  }
}
