import { timingSafeEqual } from 'node:crypto';
import { once } from 'node:events';
import { promisify } from 'node:util';
import type { ServerType } from '@hono/node-server';
import { serve } from '@hono/node-server';
import { Hono } from 'hono';
import { bodyLimit } from 'hono/body-limit';
import type { SimpleJSONRPCMethod } from 'json-rpc-2.0';
import { JSONRPCErrorException, JSONRPCServer } from 'json-rpc-2.0';
import type { Log } from '../logging/logger';
import { log } from '../logging/logger';

export interface RPCServerOptions {
  hostname?: string;
  authToken?: string;
  logger?: Log;
  /** TCP port to listen on. Defaults to 0, which lets the OS pick a free port. */
  port?: number;
}

export interface RPCServer {
  readonly app: Hono;
  readonly server: JSONRPCServer;
  addMethod(name: string, method: SimpleJSONRPCMethod): void;
  removeMethod(name: string): void;
  /** Resolve when listening; repeated calls reuse the HTTP server. Reject on startup failure or while closing. */
  start(): Promise<ServerType>;
  /** Drain HTTP requests, preserving RPC methods. Log shutdown progress when a reason is provided. */
  close(reason?: string | null): Promise<void>;
}

const closeHTTPServer = async (server: ServerType | null): Promise<void> => {
  if (server === null) {
    return;
  }

  try {
    await promisify(server.close.bind(server))();
  } catch (error) {
    if (error instanceof Error && 'code' in error && error.code === 'ERR_SERVER_NOT_RUNNING') {
      return;
    }
    throw error;
  }
};

export const createRPCServer = ({
  hostname = '127.0.0.1',
  port = 0,
  authToken,
  logger = log,
}: RPCServerOptions = {}): RPCServer => {
  const app = new Hono();
  const server = new JSONRPCServer({
    errorListener(_message, error) {
      // Declared operation/validation failures are already returned to the client.
      if (!(error instanceof JSONRPCErrorException))
        logger('error', 'RPC method failed', { error });
    },
  });

  let httpServer: ServerType | null = null;
  let httpServerPromise: Promise<ServerType> | null = null;
  let shutdownPromise: Promise<void> | null = null;

  const ensureHTTPServerListening = async (): Promise<ServerType> => {
    if (httpServer === null) {
      httpServer = serve({ fetch: app.fetch, hostname, port });
    }
    const http = httpServer;
    if (!http.listening) {
      await once(http, 'listening');
    }
    return http;
  };

  const stop = async (reason: string | null): Promise<void> => {
    if (reason !== null) {
      logger('info', 'RPC server shutdown started', { reason });
    }

    try {
      // Settle pending startup before closing, including a failed listen attempt.
      await httpServerPromise?.catch(() => {});
      // Explicitly close the listener and drain requests; setting exitCode alone cannot stop it.
      await closeHTTPServer(httpServer);

      httpServer = null;
      httpServerPromise = null;

      if (reason !== null) {
        logger('info', 'RPC server shutdown completed');
      }
    } finally {
      shutdownPromise = null;
    }
  };

  if (authToken !== undefined) {
    app.use('/rpc', async (c, next) => {
      const expected = Buffer.from(`Bearer ${authToken}`);
      const received = Buffer.from(c.req.header('Authorization') ?? '');
      if (expected.length !== received.length || !timingSafeEqual(expected, received)) {
        return c.json({ error: 'Unauthorized' }, 401);
      }
      return next();
    });
  }

  app.use('/rpc', bodyLimit({ maxSize: 4 * 1024 * 1024 }));

  app.post('/rpc', async (c) => {
    // Let the RPC library handle parsing, validation and protocol errors.
    const response = await server.receiveJSON(await c.req.text());
    return response === null ? c.body(null, 204) : c.json(response);
  });

  return {
    app,
    server,

    addMethod(name: string, method: SimpleJSONRPCMethod) {
      server.addMethod(name, async (params, serverParams) => {
        const started = Date.now();
        try {
          return await method(params, serverParams);
        } finally {
          logger('debug', 'RPC method completed', {
            method: name,
            durationMs: Date.now() - started,
          });
        }
      });
    },

    removeMethod(name: string) {
      server.removeMethod(name);
    },

    async start() {
      if (shutdownPromise !== null) {
        throw new Error('Cannot start the RPC server while it is closing');
      }

      if (httpServerPromise === null) {
        httpServerPromise = ensureHTTPServerListening();
      }

      return httpServerPromise;
    },

    close(reason: string | null = null) {
      if (shutdownPromise === null) {
        shutdownPromise = stop(reason);
      }

      return shutdownPromise;
    },
  };
};
