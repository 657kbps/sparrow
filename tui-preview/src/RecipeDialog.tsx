import { useEffect, useRef, useState } from 'react';
import { Icon } from './Icons';
import type { RecipeData } from './model';
import { parseRecipe } from './model';

export function download(text: string, filename: string) {
  const url = URL.createObjectURL(new Blob([text], { type: 'application/json' }));
  const link = document.createElement('a');
  link.href = url;
  link.download = filename;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

export function RecipeDialog({
  data,
  legacy,
  onClose,
  onImport,
  notify,
}: {
  data: RecipeData;
  legacy: string | null;
  onClose: () => void;
  onImport: (data: RecipeData) => void;
  notify: (message: string) => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const textarea = useRef<HTMLTextAreaElement>(null);
  const [text, setText] = useState(() => JSON.stringify(data, null, 2));
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    dialog.current?.showModal();
  }, []);
  async function copy() {
    try {
      const validated = parseRecipe(text);
      await navigator.clipboard.writeText(JSON.stringify(validated, null, 2));
      notify('配方已复制');
      setError(null);
    } catch {
      textarea.current?.focus();
      textarea.current?.select();
      setError('无法复制，请检查配方或手动复制选中的内容。');
    }
  }
  return (
    <dialog
      ref={dialog}
      onCancel={onClose}
      onClose={onClose}
      aria-labelledby="recipe-title"
      className="recipe-dialog"
    >
      <div className="flex items-center justify-between border-b border-white/8 px-5 py-4">
        <h2 id="recipe-title" className="font-medium">
          配方 JSON
        </h2>
        <button type="button" className="icon-button" aria-label="关闭配方" onClick={onClose}>
          <Icon name="close" />
        </button>
      </div>
      <div className="p-5">
        <textarea
          ref={textarea}
          className="h-80 w-full resize-y rounded-lg border border-white/10 bg-black/20 p-3 font-mono text-xs leading-relaxed text-zinc-300"
          aria-label="配方 JSON"
          value={text}
          onChange={(event) => setText(event.target.value)}
          spellCheck={false}
        />
        {error !== null && (
          <p role="alert" className="mt-3 text-xs text-rose-300">
            {error}
          </p>
        )}
        <div className="mt-4 flex flex-wrap items-center gap-2">
          <button type="button" className="button button-primary" onClick={copy}>
            <Icon name="copy" />
            复制
          </button>
          <button
            type="button"
            className="button"
            onClick={() => download(JSON.stringify(data, null, 2), 'sparrow-tui-color-recipe.json')}
          >
            <Icon name="download" />
            下载
          </button>
          <button
            type="button"
            className="button ml-auto"
            onClick={() => {
              try {
                onImport(parseRecipe(text));
                onClose();
              } catch (reason) {
                setError(`导入失败：${reason instanceof Error ? reason.message : String(reason)}`);
              }
            }}
          >
            导入
          </button>
        </div>
        {legacy !== null && (
          <button
            type="button"
            className="mt-4 text-xs text-zinc-400 hover:text-zinc-200"
            onClick={() => download(legacy, 'sparrow-tui-colors-v1-backup.json')}
          >
            下载旧版草稿
          </button>
        )}
      </div>
    </dialog>
  );
}
