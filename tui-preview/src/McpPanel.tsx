import type { RefObject } from 'react';
import { useEffect, useRef } from 'react';
import type { McpState } from './mcp';
import { mcpStatusLabels, selectMcp } from './mcp';

export function McpPanel({
  state,
  setState,
  contentRef,
}: {
  state: McpState;
  setState: (state: McpState) => void;
  contentRef: RefObject<HTMLDivElement | null>;
}) {
  const selectedRef = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    selectedRef.current?.scrollIntoView({ block: 'nearest' });
  }, [state.selected]);
  return (
    <section className="overlay" aria-label="MCP 服务器预览">
      <div className="overlay-content" ref={contentRef}>
        <div className="overlay-title">MCP Servers (current session)</div>
        {state.servers.length === 0 ? (
          <div className="terminal-muted">
            No MCP servers configured
            <br />
            Configure ~/.config/sparrow/mcp.json
          </div>
        ) : (
          <div role="tree" aria-label="MCP 服务器">
            {state.servers.map((server, index) => {
              const open = state.expanded.includes(server.name);
              return (
                <div key={server.name}>
                  <button
                    type="button"
                    ref={index === state.selected ? selectedRef : null}
                    className="session-row"
                    role="treeitem"
                    aria-selected={state.selected === index}
                    aria-expanded={open}
                    onClick={() => setState(selectMcp(state, index))}
                  >
                    <span>
                      {open ? '-' : '+'} {server.name}
                    </span>
                    <span className="mcp-status">{mcpStatusLabels[server.status]}</span>
                  </button>
                  {open && (
                    <div className="mcp-tools">
                      {server.status === 'connecting' && (
                        <div className="terminal-muted">Loading tools...</div>
                      )}
                      {server.status === 'failed' && (
                        <div className="terminal-muted">
                          Failed to connect. Collapse and expand to retry.
                        </div>
                      )}
                      {server.tools !== null ? (
                        server.tools.length === 0 ? (
                          <div className="terminal-muted">No tools available</div>
                        ) : (
                          server.tools.map((name) => <div key={name}>{name}</div>)
                        )
                      ) : (
                        server.status !== 'connecting' &&
                        server.status !== 'failed' && (
                          <div className="terminal-muted">
                            {server.enabled
                              ? 'Tool list not loaded'
                              : 'Enable this server to load its tools'}
                          </div>
                        )
                      )}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>
      <div className="mcp-footer terminal-muted">
        Up/Down: select　Space: enable/disable　Enter: tools
        <br />
        PageUp/PageDown: scroll　Esc / Ctrl+`: return
      </div>
    </section>
  );
}
