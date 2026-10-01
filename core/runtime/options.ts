import { parseArgs } from 'node:util';
import type { RPCServerOptions } from '../rpc/server';

const parsePort = (value: string | undefined): number | undefined => {
  if (value === undefined) {
    return undefined;
  }

  const port = Number(value);
  if (!Number.isInteger(port) || port < 0 || port > 65535) {
    throw new Error(`Invalid port: ${value}`);
  }

  return port;
};

export const parseServerOptions = async (argv?: string[]): Promise<RPCServerOptions> => {
  const { values } = parseArgs({
    ...(argv === undefined ? {} : { args: argv }),
    options: {
      host: { type: 'string' },
      port: { type: 'string' },
    },
  });

  const options: RPCServerOptions = {};
  if (values.host !== undefined) {
    options.hostname = values.host;
  }

  const port = parsePort(values.port);
  if (port !== undefined) {
    options.port = port;
  }

  return options;
};
