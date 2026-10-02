import { StringDecoder } from 'node:string_decoder';

/** Drain both pipes while retaining only the shared byte budget and complete UTF-8 characters. */
export class BoundedOutput {
  private readonly stdout = new StringDecoder('utf8');
  private readonly stderr = new StringDecoder('utf8');
  private text = '';
  private bytes = 0;
  private truncated = false;

  constructor(private readonly limit: number) {}

  collect(source: 'stdout' | 'stderr', chunk: Buffer): void {
    const kept = chunk.subarray(0, Math.max(0, this.limit - this.bytes));
    this.bytes += kept.length;
    this.text += this[source].write(kept);
    if (kept.length < chunk.length) this.truncated = true;
  }

  metadata(): { outputBytes: number; truncated: boolean } {
    return { outputBytes: this.bytes, truncated: this.truncated };
  }

  finish(): string {
    // StringDecoder.end emits a replacement character for a truncated sequence.
    if (this.truncated) return `${this.text}\n[Output truncated at ${this.limit} bytes]`;
    return this.text + this.stdout.end() + this.stderr.end();
  }
}
