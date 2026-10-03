# 本地补丁

本目录是 `tui-markdown` 0.3.10 的 vendored 副本（上游：<https://github.com/joshka/tui-markdown>，
MIT OR Apache-2.0，许可证文本见同目录 `LICENSE-MIT` 与 `LICENSE-APACHE`），
根 `Cargo.toml` 通过 `[patch.crates-io]` 引用。上游把语法集写死为 syntect 自带的 75 种语法，
没有注入入口，所以这里只做最小改动：`Options::syntax_set` 注入点和表格表体行间分隔线。

## `Options::syntax_set`

- `src/options.rs`：新增 `syntax_set: Option<&'static SyntaxSet>` 字段、
  `Options::syntax_set` 与 `Options::selected_syntax_set`。
- `src/renderer/mod.rs`：把选项里的语法集传给 `TextWriter`。
- `src/renderer/code.rs`：查找语法（`set_code_highlighter`）和高亮（`push_highlighted_text`）
  都改用配置的语法集，未配置时回退到 syntect 内置集合。

sparrow 传入的是启动时构建一次、进程内共享的语法集，所以这里取 `&'static SyntaxSet`；
如果需要支持调用方自己构造的临时语法集，可改成借用或持有所有权的形式。

## 表格行分隔线

- `src/renderer/table.rs`：`TableBuilder::render` 在表体每行之后插入一条与表头相同的分隔线
  （`SEPARATOR`，原 `HEADER_SEPARATOR`），最后一行以底边框结束，不重复画线；同一逻辑行的
  折行内容保持在同一行块内。
- 参考 pi-agent（pi-tui）的 `renderTable`：它同样在除最后一行外的每条表体行后插入
  `separatorLine`。sparrow 沿用本地 `StyleSheet::table_border` 给分隔线着色，与表头分隔线
  和边框一致。

## 重新同步上游

升级 `tui-markdown` 时，用发布包覆盖本目录后在补丁处重新应用上面的改动：

```bash
version=0.3.10
curl -L "https://static.crates.io/crates/tui-markdown/tui-markdown-$version.crate" | tar -xz
cp -r "tui-markdown-$version/src" vendor/tui-markdown/
cp "tui-markdown-$version/README.md" "tui-markdown-$version/CHANGELOG.md" vendor/tui-markdown/
sed '1,10d' "tui-markdown-$version/Cargo.toml" > vendor/tui-markdown/Cargo.toml
```

发布包的 `Cargo.toml` 带有 cargo 自动生成的头部注释，上面用 `sed` 去掉前 10 行；
许可证文本需要从上游仓库单独下载。改完后同步根 `Cargo.toml` 的版本号并运行 `cargo test`。
