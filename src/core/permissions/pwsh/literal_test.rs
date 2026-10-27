use super::*;

#[test]
fn stages_are_literal_and_only_trailing_null_sinks_are_normalized() {
    for (script, expected) in [
        (
            "Get-Location; Get-ChildItem -Force | Select-Object Mode,Length,Name;",
            vec![
                "Get-Location",
                "Get-ChildItem -Force",
                "Select-Object Mode,Length,Name",
            ],
        ),
        (
            "git status --short; git log --oneline -5 2>$null",
            vec!["git status --short", "git log --oneline -5"],
        ),
        (
            "git status >$null | Select-Object Name 2> $NULL 3>$null ;",
            vec!["git status", "Select-Object Name"],
        ),
        (
            " ; Get-Location\t*>$Null; ; git status 2 > $null; ",
            vec!["Get-Location", "git status 2"],
        ),
        (
            "Write-Output 'literal | ; > file' | Select-Object 'Name'",
            vec!["Write-Output 'literal | ; > file'", "Select-Object 'Name'"],
        ),
        (
            "Write-Output “literal | ;” | Select-Object 'it''s a property'",
            vec![
                "Write-Output “literal | ;”",
                "Select-Object 'it''s a property'",
            ],
        ),
    ] {
        let parsed = parse(script).unwrap_or_else(|| panic!("{script}"));
        assert_eq!(
            parsed.iter().map(|unit| unit.command).collect::<Vec<_>>(),
            expected,
            "{script}"
        );
    }
    let unicode = parse("Get-ChildItem '目录/报告.txt' | Select-Object 名称").unwrap();
    assert_eq!(unicode[0].command, "Get-ChildItem '目录/报告.txt'");
    assert_eq!(unicode[1].command, "Select-Object 名称");
    for stream in ["", "1", "2", "3", "4", "5", "6", "*"] {
        let script = format!("git status {stream}>$null");
        let parsed = parse(&script).unwrap();
        assert_eq!(parsed[0].text, script);
        assert_eq!(parsed[0].command, "git status");
    }
}

#[test]
fn ambiguous_operators_targets_and_executions_remain_opaque() {
    for script in [
        "git status |",
        "| git status",
        "git status || git diff",
        "git status && git diff",
        "git status |& git diff",
        "git status & git diff",
        "git status | ; git diff",
        "git status | | git diff",
        "git status |\ngit diff",
        "git status\ngit diff",
        "git status 2>&1",
        "git status *>&1",
        "git status >file.txt",
        "git status >>file.txt",
        "git status >>$null",
        "git status <input.txt",
        "git status 0>$null",
        "git status 7>$null",
        "git status 12>$null",
        "git status 2>$null3",
        "git status 2>$null.txt",
        "git status 2>$null/path",
        "git status 2>$null\\path",
        "git status 2>$null:$x",
        "git status 2>$null,$x",
        "git status 2>$null[0]",
        "git status 2>${null}",
        "git status 2>$global:null",
        "git status 2>'$null'",
        "git status 2>\"$null\"",
        "git status 2>($null)",
        "git status 2>$null extra",
        "git status 2>$null>$null",
        "git status 2>$null#comment",
        "git status>$null",
        "Write-Output x>$null",
        "git status --% 2>$null",
        "git status $null",
        "git status $env:PATH",
        "git status $(Get-Location)",
        "Get-ChildItem | Select-Object @{Name='x';Expression={Remove-Item x}}",
        "Get-ChildItem | ForEach-Object { Remove-Item x }",
        "Get-ChildItem | & $cmd",
        "Get-ChildItem | . script.ps1",
        "Get-ChildItem | Invoke-Expression",
        "Get-ChildItem | pwsh -Command x",
        "Get-ChildItem | cmd.exe /c x",
        "r\"m\" victim | Select-Object Name",
        "'Get-Location' | Select-Object Path",
        "git diff `\n --stat",
        "Write-Output 'unclosed",
        "git status\0 | git diff",
        "git status\u{85}| git diff",
        "git status\u{2028}| git diff",
        "git status\u{a0}| git diff",
        "git status #comment\n | git diff",
        "git status <# comment #> | git diff",
        "git status | exit",
        "Get-Location | \u{212a}ill",
        "Get-Location | Remov\u{200b}e-Item victim",
        "Get-Location | C:\\用户\\command.exe",
    ] {
        assert!(
            parse(script).is_none(),
            "Must not treat as a literal pipeline: {script}"
        );
    }
}

#[test]
fn redirect_normalization_preserves_raw_deny_candidates() {
    let script = "Get-Location 2>$null | gl 3>$null";
    let parsed = super::super::parser::parse_script(script);
    assert!(!parsed.has_opaque_syntax);
    assert_eq!(parsed.units[0].text, "Get-Location 2>$null");
    assert_eq!(parsed.units[1].text, "gl 3>$null");
    assert_eq!(parsed.literal_units[0].text, "Get-Location 2>$null");
    assert_eq!(
        parsed.literal_units[0].executed_unit.as_deref(),
        Some("Get-Location")
    );
    assert_eq!(parsed.literal_units[1].executed_unit.as_deref(), Some("gl"));
    assert!(
        parsed.literal_units[1]
            .deny_spellings
            .contains(&"get-location".into())
    );
}
