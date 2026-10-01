export interface InitialRequest {
  signal: AbortSignal;
  responded(): void;
  readonly timedOut: boolean;
}

/** Limit connection/initial response only; the caller's cancellation stays active while streaming. */
export async function withInitialTimeout<T>(
  signal: AbortSignal,
  timeoutMs: number,
  work: (request: InitialRequest) => Promise<T>,
): Promise<T> {
  const deadline = new AbortController();
  const timer = setTimeout(() => deadline.abort(), timeoutMs);
  const request: InitialRequest = {
    signal: AbortSignal.any([signal, deadline.signal]),
    responded: () => clearTimeout(timer),
    get timedOut() {
      return deadline.signal.aborted;
    },
  };
  try {
    return await work(request);
  } finally {
    clearTimeout(timer);
  }
}
