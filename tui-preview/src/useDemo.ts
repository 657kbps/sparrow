import { useCallback, useEffect, useState } from 'react';

export function useDemo(active: boolean) {
  const [startedAt, setStartedAt] = useState<number | null>(() =>
    active ? performance.now() : null,
  );
  const [finished, setFinished] = useState<number | null>(null);
  const [elapsed, setElapsed] = useState(0);

  useEffect(() => {
    if (active && startedAt === null) {
      setStartedAt(performance.now());
      return;
    }
    let timer: ReturnType<typeof setInterval> | null = null;
    const stop = () => {
      if (timer !== null) clearInterval(timer);
      timer = null;
    };
    const start = () => {
      stop();
      if (active && startedAt !== null && finished === null && !document.hidden) {
        const tick = () => setElapsed(performance.now() - startedAt);
        tick();
        timer = setInterval(tick, 80);
      }
    };
    start();
    document.addEventListener('visibilitychange', start);
    window.addEventListener('pagehide', stop);
    window.addEventListener('pageshow', start);
    return () => {
      stop();
      document.removeEventListener('visibilitychange', start);
      window.removeEventListener('pagehide', stop);
      window.removeEventListener('pageshow', start);
    };
  }, [active, finished, startedAt]);

  const restart = useCallback(() => {
    setStartedAt(performance.now());
    setElapsed(0);
    setFinished(null);
  }, []);
  const finish = () => {
    if (startedAt !== null) setFinished(performance.now() - startedAt);
  };
  return { elapsed: finished ?? elapsed, finished, restart, finish };
}

export type Demo = ReturnType<typeof useDemo>;
