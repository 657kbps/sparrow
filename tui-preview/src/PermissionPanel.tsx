import type { PermissionExample } from './permissions';
import {
  permissionDetails,
  permissionHint,
  permissionLabels,
  permissionLetters,
} from './permissions';

export function PermissionPanel({ example }: { example: PermissionExample }) {
  const selected = example.mode === 'reason' ? 3 : 0;
  return (
    <section className="permission-panel" aria-label="权限确认样式">
      <h2 className="permission-title">Permission Required</h2>
      <pre className="permission-details">{permissionDetails(example)}</pre>
      {example.mode === 'reason' ? (
        <div className="permission-reason">
          <div className="terminal-muted">Reason (sent to model):</div>
          <pre className="permission-reason-text">
            {example.reason ?? ''}
            <span className="cursor" aria-hidden="true">
              {' '}
            </span>
          </pre>
        </div>
      ) : (
        <div className="permission-options">
          {permissionLabels(example).map((label, index) => (
            <div className="permission-option" key={label}>
              <span className="permission-marker" aria-hidden="true">
                {selected === index ? '▶ ' : '  '}
              </span>
              ({permissionLetters[index]}) {label}
            </div>
          ))}
        </div>
      )}
      <pre className="permission-hint terminal-muted">{permissionHint(example)}</pre>
    </section>
  );
}
