import { once } from 'node:events';
import { promisify } from 'node:util';
import type { ServerType } from '@hono/node-server';
import { serve } from '@hono/node-server';
import { Hono } from 'hono';
import type { SimpleJSONRPCMethod } from 'json-rpc-2.0';
import { JSONRPCServer } from 'json-rpc-2.0';

export interface RPCServerOptions {
  hostname?: string;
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
}: RPCServerOptions = {}): RPCServer => {
  const app = new Hono();
  const server = new JSONRPCServer();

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
      console.log(`\nReceived ${reason}, shutting down RPC server...`);
    }

    try {
      // Settle pending startup before closing, including a failed listen attempt.
      await httpServerPromise?.catch(() => {});
      // Explicitly close the listener and drain requests; setting exitCode alone cannot stop it.
      await closeHTTPServer(httpServer);

      httpServer = null;
      httpServerPromise = null;

      if (reason !== null) {
        console.log('Shut down.');
      }
    } finally {
      shutdownPromise = null;
    }
  };

  app.post('/rpc', async (c) => {
    // Let the RPC library handle parsing, validation and protocol errors.
    const response = await server.receiveJSON(await c.req.text());
    return response === null ? c.body(null, 204) : c.json(response);
  });

  return {
    app,
    server,

    addMethod(name: string, method: SimpleJSONRPCMethod) {
      server.addMethod(name, method);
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
