import type { ReactNode } from 'react';
import { useRef, useState } from 'react';
import { toolCommand } from '../../core/agent/tool-command';
import { model } from './model';
import { useDemo } from './useDemo';

export function Message({ kind, children }: { kind: string; children: ReactNode }) {
  return <div className={`message ${kind}`}>{children}</div>;
}

export function Compaction({ finished, elapsed }: { finished: boolean; elapsed: number }) {
  return (
    <Message kind="compaction">
      <div className="compaction-divider">
        <span className="compaction-label">{model.compactionLabel(finished, elapsed)}</span>
      </div>
    </Message>
  );
}

export function ExpandedBody({
  children,
  className = '',
  onCollapse,
}: {
  children: ReactNode;
  className?: string;
  onCollapse: () => void;
}) {
  const down = useRef<{ x: number; y: number; dragged: boolean } | null>(null);
  const collapse = (element: HTMLElement) => {
    // Close the native disclosure before its queued toggle event can update React state.
    const details = element.closest('details');
    if (details) details.open = false;
    onCollapse();
  };
  return (
    // biome-ignore lint/a11y/useSemanticElements: A native button cannot contain preformatted blocks; this content must remain selectable.
    <div
      className={`thinking-block ${className}`}
      role="button"
      tabIndex={0}
      aria-label="收起展开内容"
      onKeyDown={(event) => {
        if (event.target === event.currentTarget && (event.key === 'Enter' || event.key === ' ')) {
          event.preventDefault();
          collapse(event.currentTarget);
        }
      }}
      onPointerDown={(event) => {
        if (event.button === 0)
          down.current = { x: event.clientX, y: event.clientY, dragged: false };
      }}
      onPointerMove={(event) => {
        if (
          down.current &&
          (event.buttons & 1) !== 0 &&
          (Math.abs(event.clientX - down.current.x) >= 4 ||
            Math.abs(event.clientY - down.current.y) >= 4)
        ) {
          down.current.dragged = true;
        }
      }}
      onPointerCancel={() => {
        down.current = null;
      }}
      onClick={(event) => {
        const dragged = down.current?.dragged ?? false;
        down.current = null;
        if (
          event.button === 0 &&
          !dragged &&
          (event.currentTarget.ownerDocument.getSelection()?.isCollapsed ?? true)
        )
          collapse(event.currentTarget);
      }}
    >
      <span className="thinking-border" aria-hidden="true" />
      {children}
    </div>
  );
}

export function Tool({
  state = 'success',
  name = 'bash',
  command = '',
  input,
  children,
  expanded = false,
}: {
  state?: 'success' | 'failure' | 'running' | 'pending';
  name?: string;
  command?: string;
  input?: Record<string, unknown>;
  children?: ReactNode;
  expanded?: boolean;
}) {
  const [open, setOpen] = useState(expanded);
  const animation = useDemo(state === 'running');
  const finished = state === 'success' || state === 'failure';
  const toolName = name.toLowerCase();
  const label = toolName === 'mcp' ? 'MCP' : name.charAt(0).toUpperCase() + name.slice(1);
  const collapsed: Record<string, string> = {
    bash: '$',
    write: '!',
    read: '%',
    edit: '&',
    mcp: '#',
  };
  const marker = finished
    ? open
      ? '-'
      : (collapsed[toolName] ?? '+')
    : state === 'running'
      ? model.spinnerFrame(animation.elapsed)
      : '~';
  const summary = input === undefined ? command : toolCommand(toolName, input);
  const detail = summary.replace(/\r/g, '').replace(/\n/g, ' ').replace(/\t/g, '    ').trim();
  const heading = (
    <>
      <span className="tool-marker" aria-hidden="true">
        {marker}
      </span>
      <span className="tool-name">{label}</span>
      {detail.length > 0 && <span className="tool-command">{detail}</span>}
    </>
  );
  if (!finished)
    return (
      <Message kind="tool">
        <div className="tool-heading">{heading}</div>
      </Message>
    );
  return (
    <details
      className="message tool"
      open={open}
      onToggle={(event) => setOpen(event.currentTarget.open)}
    >
      <summary className="tool-heading">{heading}</summary>
      <ExpandedBody className="tool-block" onCollapse={() => setOpen(false)}>
        <div className="tool-output">{children}</div>
      </ExpandedBody>
    </details>
  );
}
