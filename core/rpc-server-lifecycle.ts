import process from 'node:process';
import type { ServerType } from '@hono/node-server';
import type { RPCServer } from './rpc-server';

const SHUTDOWN_TIMEOUT_MS = 10_000;

/** Own the CLI's process listeners, fatal errors and shutdown policy. */
export class RPCServerLifecycle {
  private http: ServerType | null = null;
  private closing: Promise<void> | null = null;
  private failed = false;

  constructor(private readonly rpc: RPCServer) {}

  async start(): Promise<void> {
    process.on('SIGINT', this.onSIGINT);
    process.on('SIGTERM', this.onSIGTERM);

    try {
      this.http = await this.rpc.start();
      // A signal may have arrived while startup was pending.
      if (this.closing !== null) {
        await this.closing;
        return;
      }
      this.http.on('error', this.onServerError);
    } catch (error) {
      await this.fail('Failed to start RPC server', error);
    }
  }

  private fail(context: string, error: unknown): Promise<void> {
    if (!this.failed) {
      this.failed = true;
      console.error(`${context}:`, error);
    }
    process.exitCode = 1;
    return this.shutdown('server error');
  }

  private shutdown(reason: string): Promise<void> {
    this.closing ??= this.close(reason);
    return this.closing;
  }

  private async close(reason: string): Promise<void> {
    // Keep the timer referenced so stalled cleanup still terminates the process.
    const timer = setTimeout(() => {
      console.error('RPC server shutdown timed out.');
      process.exit(1);
    }, SHUTDOWN_TIMEOUT_MS);

    try {
      await this.rpc.close(reason);
    } catch (error) {
      console.error('Failed to close RPC server:', error);
      // Resources may still be active after failed cleanup.
      process.exit(1);
    } finally {
      clearTimeout(timer);
      this.removeListeners();
    }
  }

  private removeListeners(): void {
    process.off('SIGINT', this.onSIGINT);
    process.off('SIGTERM', this.onSIGTERM);
    this.http?.removeListener('error', this.onServerError);
  }

  private readonly onSIGINT = (): void => {
    void this.shutdown('SIGINT');
  };

  private readonly onSIGTERM = (): void => {
    void this.shutdown('SIGTERM');
  };

  private readonly onServerError = (error: unknown): void => {
    void this.fail('RPC server error', error);
  };
}
