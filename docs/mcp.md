# MCP Servers

Configure MCP servers in `~/.config/sparrow/mcp.json`:

```json
{
  "mcpServers": {
    "filesystem": {
      "command": "npx",
      "description": "Read and manage files in the configured directory",
      "args": ["-y", "@modelcontextprotocol/server-filesystem", "/path/to/dir"]
    },
    "remote": {
      "url": "http://localhost:3000/mcp",
      "type": "http"
    }
  }
}
```

## Tool Discovery

The `mcp` tool lists a server's tools and searches across enabled servers concurrently. Terms are matched case-insensitively by token prefix (splitting separators, camelCase, and acronyms) against tool names, descriptions, and input-argument names and descriptions including local `$ref` definitions; tools matching more terms rank first, with exact tokens and tool-name matches above argument matches and description matches. Search defaults to 8 results and listing to 20; `limit` (up to 100) and `offset` paginate through large catalogs, with `matched` and `nextOffset` distinguishing truncated pages from complete results.

Listing browses without modifying the model's callable tool catalog; `search` (up to the top 32 matches on the page), `describe`, and `tool` calls load or refresh schemas in the catalog, announced as a catalog change instead of rewriting the prompt prefix. The catalog keeps the 32 most recently searched or called MCP tools from enabled servers and retires the oldest beyond that; a retired tool stays reachable through a new search or `describe`.

## OAuth Login

For HTTP servers requiring OAuth, run these commands from the same working directory as Sparrow (so the same project overrides apply):

```bash
sparrow mcp login remote
sparrow mcp login remote --no-browser  # print the URL instead of opening it
sparrow mcp logout remote             # remove local credentials
```

These commands do not require model-provider setup and never launch stdio servers. Login opens the authorization URL and waits up to five minutes for a loopback callback (`127.0.0.1` by default); `Ctrl+C` cancels. With `--no-browser`, open the printed URL in a browser that can reach that loopback listener (including the Windows host when using WSL localhost forwarding). Failed or cancelled authorization preserves previous credentials.

Sparrow uses the `rmcp` SDK's OAuth authorization-code flow with PKCE S256, protected-resource/authorization-server metadata discovery, state and issuer validation, and resource indicators. OAuth requires HTTPS for resources and authorization endpoints; HTTP is allowed only on loopback for local development. Dynamic client registration is used when supported. If the server requires a pre-registered client, configure its client ID and, if necessary, client secret and registered loopback address. Servers supporting Client ID Metadata Documents can instead use `clientMetadataUrl` pointing to a hosted HTTPS document describing your client:

```json
{
  "mcpServers": {
    "remote": {
      "url": "https://example.com/mcp",
      "oauth": {
        "clientId": "your-client-id",
        "clientSecret": "$MCP_OAUTH_CLIENT_SECRET",
        "scopes": ["tools:read"],
        "redirectUri": "http://127.0.0.1:8765/callback"
      }
    }
  }
}
```

All `oauth` fields are optional. Omit `clientId` for dynamic registration and omit `scopes` for SDK scope discovery. Omit `clientSecret` for a public client. Do not embed a shared confidential-client secret in a distributed CLI; use this option only when the provider's client registration requires it and you can supply the secret securely.

| OAuth field | Behavior |
|---|---|
| `clientName` | Display name sent during dynamic registration; defaults to `Sparrow`. Use the actual identity of your client/distribution. |
| `clientUri`, `logoUri` | Optional client homepage and logo URLs sent during dynamic registration. HTTPS is required except for loopback development URLs. |
| `clientId` | Pre-registered client ID; skips dynamic registration and takes precedence over `clientMetadataUrl`. |
| `clientSecret` | Secret for a pre-registered `clientId`. Accepts a literal, `$ENV_VAR`, or `${ENV_VAR}`; shell commands are not supported. Prefer an environment reference. It is resolved again on reconnect and not copied into the OAuth cache. |
| `clientMetadataUrl` | Operator-hosted HTTPS Client ID Metadata Document; used when the authorization server advertises support, otherwise registration falls back to DCR. |
| `scopes` | Array of requested scope tokens. `scope` is also accepted as a space-delimited string; do not configure both. |
| `redirectUri` | HTTP loopback callback on `localhost`, `127.0.0.1`, or `[::1]`, with a configurable path. Use an exact registered port, or `{port}` for an OS-assigned port, e.g. `http://localhost:{port}/oauth/callback`. No query, fragment, or user info is allowed. |
| `callbackPort` | Backwards-compatible port for the default `http://127.0.0.1:<port>/callback`. Omit it or use `0` for an OS-assigned port; do not combine a nonzero value with `redirectUri`. |
| `authorizationParams` | Extra browser-authorization parameters, e.g. `{"access_type":"offline","prompt":"consent"}`. Cannot override SDK flow parameters, credential parameters, or parameters already supplied by the authorization server. |

Dynamic registration uses the SDK's native PKCE flow and can retain a returned `client_secret` and its expiry alongside the registered client ID, redirect URIs, and issuer. These credentials are restored after restart for both `client_secret_basic` and `client_secret_post` token authentication. Refresh-token rotation preserves the registration; if a refresh response omits a new refresh token, the existing one is kept. An expired dynamic client secret requires a fresh login. Servers may still require their own client approval; changing metadata does not grant official provider approval, and Sparrow has no provider-specific identity overrides.

OAuth for stdio is not supported; stdio servers manage their own authentication through their process/environment.

Tokens and dynamically issued client registration secrets are stored separately from configuration in `~/.config/sparrow/mcp-auth/`, keyed by server name, exact resource URL, headers, and OAuth settings. Cache files are mode `600` and newly created directories mode `700`. Keep this directory private and out of version control. Existing public-client caches remain readable; newly added optional settings do not change their identity when omitted. Changing authentication identity requires a new login; log out **before** changing it to remove the old cache. Logout deletes local credentials only, not remote grants; revoke access at the provider to revoke issued tokens. Existing in-flight requests may still finish.

Connections silently reuse cached tokens and persist refreshed tokens, coordinating refresh/login/logout across processes. Normal MCP tools never open a browser or start interactive authorization. After login, reconnect the server (or restart Sparrow); after logout, reconnect/disconnect existing sessions as needed. If no cache exists, public servers and manually configured `headers.Authorization` still work as before. An explicit `oauth` object requires login; it cannot be combined with an Authorization header. Expired/revoked credentials or additional required scopes may require running login again. Registration failures report the endpoint, HTTP status, and a safe server-error summary, distinguishing server denial from missing dynamic-registration support. Endpoint credentials/query strings and arbitrary response bodies are omitted to avoid leaking secrets.

## Project Overrides

A project can patch the global configuration with `.sparrow/mcp.json` in the working directory. It shares the `mcpServers` / `settings` shape with the global file, but its entries are field-level patches: every field present in a project entry replaces the corresponding global value and absent fields inherit it, so a project only lists what it changes. A project entry may also define a server that does not exist globally. Explicit `null` clears the nullable `command`, `description`, `cwd`, `url`, `type`, and `oauth` fields, which lets a project switch a server between stdio and HTTP:

```json
{
  "mcpServers": {
    "filesystem": { "disabled": false },
    "remote": { "command": null, "url": "http://localhost:4000/mcp", "type": "http" }
  },
  "settings": { "timeoutMs": 10000 }
}
```

The collection fields `args`, `env`, and `headers`, and the `oauth` object are replaced as whole values when present; `settings` merges per field. Precedence is global < project < ACP client configuration: client-supplied `mcpServers` replace whole entries. Project files are untrusted project content like `AGENTS.md` — enabling a server and connecting to it runs its command.

Enabled server names and optional `description` metadata are included in the system prompt before the first model request. Descriptions are normalized and limited to 200 characters. Disabled servers, connection settings, credentials, live status, and full tool schemas are not included in this directory. Listing a server does not verify its connection or grant access to call it.

Servers remain lazy: the model discovers, lists, and calls server-provided tools through the built-in `mcp` gateway, which loads selected tool schemas on demand. Use `mcp({})` for live connection status; idle disconnects and failures do not remove enabled servers from the prompt directory.

After editing, adding, or removing servers in either `mcp.json`, run `/reload` while the agent is idle. Invalid reloads preserve the previous configuration. Runtime enable/disable actions in `/mcp` take effect in the next model request, including follow-up requests in a tool loop; they do not rewrite a request already in flight or persist the switch to `mcp.json`. Restoring a session or switching workspaces refreshes the directory from configuration. There is no automatic file watching or remote tool-change notification handling.
