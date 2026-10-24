//! PowerShell cmdlet and alias mappings, casing normalization, and command word extraction.

/// Default aliases provided by PowerShell 7 on Windows. Only real aliases may
/// inherit allows; native executables and wrapper functions are not equivalent.
const ALIAS_TABLE: &[(&str, &[&str])] = &[
    // Destructive file / disk operations
    ("remove-item", &["rm", "del", "erase", "rd", "ri", "rmdir"]),
    ("remove-itemproperty", &["rp"]),
    ("clear-item", &["cli"]),
    ("clear-itemproperty", &["clp"]),
    ("clear-content", &["clc"]),
    ("clear-disk", &[]),
    ("initialize-disk", &[]),
    ("format-volume", &[]),
    ("remove-partition", &[]),
    ("remove-volume", &[]),
    ("format", &[]),
    ("diskpart", &[]),
    // Dynamic / Execution / Elevation
    ("invoke-expression", &["iex"]),
    ("invoke-command", &["icm"]),
    ("start-process", &["saps", "start"]),
    ("invoke-item", &["ii"]),
    // Web / Download
    ("invoke-webrequest", &["iwr"]),
    ("invoke-restmethod", &["irm"]),
    ("start-bitstransfer", &[]),
    // Safe Introspection
    ("get-childitem", &["gci", "ls", "dir"]),
    ("get-content", &["gc", "cat", "type"]),
    ("get-command", &["gcm"]),
    ("get-help", &[]),
    ("get-item", &["gi"]),
    ("get-itemproperty", &["gp"]),
    ("get-location", &["gl", "pwd"]),
    ("get-member", &["gm"]),
    ("get-process", &["gps", "ps"]),
    ("select-string", &["sls"]),
    ("measure-object", &["measure"]),
    // Navigation and mutation
    ("set-location", &["sl", "cd", "chdir"]),
    ("copy-item", &["cpi", "cp", "copy"]),
    ("move-item", &["mi", "mv", "move"]),
    ("rename-item", &["rni", "ren"]),
    ("new-item", &["ni"]),
    ("set-content", &[]),
    ("add-content", &["ac"]),
    ("stop-process", &["spps", "kill"]),
    ("where-object", &["where", "?"]),
    ("foreach-object", &["foreach", "%"]),
    ("select-object", &["select"]),
    ("sort-object", &["sort"]),
    ("tee-object", &["tee"]),
    ("write-output", &["echo", "write"]),
    // Windows shell executables are recognized separately for denials.
    ("powershell", &[]),
    ("pwsh", &[]),
    ("cmd", &[]),
];

/// Preserve conservative denial coverage for legacy aliases, native executable
/// spellings and wrappers. These names must never broaden an allow rule.
const DENY_EQUIVALENTS: &[(&str, &[&str])] = &[
    ("set-content", &["sc"]),
    ("invoke-webrequest", &["curl", "wget"]),
    ("stop-process", &["spp"]),
    ("get-help", &["help", "man"]),
    ("format", &["format.com", "format.exe"]),
    ("diskpart", &["diskpart.exe"]),
    ("powershell", &["powershell.exe"]),
    ("pwsh", &["pwsh.exe"]),
    ("cmd", &["cmd.exe"]),
];

/// De-obfuscate an unquoted command word by removing backtick escape characters.
///
/// In PowerShell, `` r`m `` or `` r`e`m`o`v`e`-`i`t`e`m `` evaluates to `rm` or `remove-item`.
pub(crate) fn deobfuscate_word(word: &str) -> String {
    word.replace('`', "")
}

/// Strip a module qualifier or executable directory for deny/syntax inspection.
/// Never use this basename to inherit an unqualified allow rule.
pub(crate) fn strip_module_qualification(command_word: &str) -> &str {
    command_word
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(command_word)
}

/// Find an equivalence group, then collect all of its names. Denial groups may
/// extend a real alias group, but must not leak into allow candidates.
fn alternate_names(word: &str, for_deny: bool) -> Vec<String> {
    let lower = word.to_ascii_lowercase();
    let extra = if for_deny { DENY_EQUIVALENTS } else { &[] };
    let Some((canonical, _)) = ALIAS_TABLE
        .iter()
        .chain(extra)
        .find(|(canonical, aliases)| *canonical == lower || aliases.contains(&lower.as_str()))
    else {
        return Vec::new();
    };
    let mut names = Vec::new();
    if *canonical != lower {
        names.push((*canonical).to_string());
    }
    for (name, aliases) in ALIAS_TABLE.iter().chain(extra) {
        if name != canonical {
            continue;
        }
        for alias in *aliases {
            if *alias != lower {
                names.push((*alias).to_string());
            }
        }
    }
    names
}

/// Alternative names for allow matching must preserve executable/module identity.
/// A path or module-qualified name is not interchangeable with a bare cmdlet.
pub(crate) fn generate_spellings(command_word: &str, args_suffix: &str) -> Vec<String> {
    let deobf = deobfuscate_word(command_word);
    let qualified = deobf.contains(['\\', '/', ':']);
    let alternatives = if qualified {
        Vec::new()
    } else {
        alternate_names(&deobf, false)
    };
    spellings(&deobf, args_suffix, alternatives)
}

/// Broader candidates are only used to discover denials, never to grant access.
/// Keep recognizing e.g. module-qualified Remove-Item and its aliases.
pub(crate) fn generate_deny_spellings(command_word: &str, args_suffix: &str) -> Vec<String> {
    let deobf = deobfuscate_word(command_word);
    let word = strip_module_qualification(&deobf);
    spellings(word, args_suffix, alternate_names(word, true))
}

fn spellings(word: &str, args_suffix: &str, alternatives: Vec<String>) -> Vec<String> {
    let suffix = if args_suffix.trim().is_empty() {
        String::new()
    } else {
        format!(" {}", args_suffix.trim_start())
    };
    let args_suffix = suffix.as_str();
    // Include the normalized original name as well as aliases, so tabs and
    // multiple spaces cannot evade a `Remove-Item *` rule.
    let mut spellings = vec![format!("{word}{args_suffix}")];
    for alt in alternatives {
        let spelling = if args_suffix.is_empty() {
            alt
        } else {
            format!("{alt}{args_suffix}")
        };
        if !spellings.contains(&spelling) {
            spellings.push(spelling);
        }
    }

    spellings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_spellings_generation() {
        let spellings = generate_spellings("rm", " -Force file.txt");
        assert!(spellings.contains(&"remove-item -Force file.txt".to_string()));
        assert!(spellings.contains(&"del -Force file.txt".to_string()));

        let spellings_canonical = generate_spellings("Remove-Item", " -Recurse C:\\test");
        assert!(spellings_canonical.contains(&"rm -Recurse C:\\test".to_string()));
        assert!(spellings_canonical.contains(&"del -Recurse C:\\test".to_string()));

        let spellings_format = generate_deny_spellings("format", " C:");
        assert!(spellings_format.contains(&"format.com C:".to_string()));
    }

    #[test]
    fn legacy_aliases_and_native_spellings_are_deny_only() {
        for (canonical, equivalents) in DENY_EQUIVALENTS {
            let allows = generate_spellings(canonical, " argument");
            let denials = generate_deny_spellings(canonical, " argument");
            for equivalent in *equivalents {
                let candidate = format!("{equivalent} argument");
                assert!(!allows.contains(&candidate), "{canonical}: {candidate}");
                assert!(denials.contains(&candidate), "{canonical}: {candidate}");
                for word in [equivalent.to_string(), equivalent.to_ascii_uppercase()] {
                    assert_eq!(
                        generate_spellings(&word, " argument"),
                        [format!("{word} argument")]
                    );
                    assert!(
                        generate_deny_spellings(&word, " argument")
                            .contains(&format!("{canonical} argument")),
                        "{word}"
                    );
                }
            }
        }
        assert!(generate_spellings("iwr", " uri").contains(&"invoke-webrequest uri".into()));
        assert!(generate_deny_spellings("curl", " uri").contains(&"iwr uri".into()));
        assert!(generate_deny_spellings("iwr", " uri").contains(&"curl uri".into()));
        assert!(generate_spellings("spps", " process").contains(&"stop-process process".into()));
    }

    #[test]
    fn test_deobfuscation_and_module_qualification() {
        assert_eq!(deobfuscate_word("r`m"), "rm");
        assert_eq!(deobfuscate_word("r`e`m`o`v`e`-`i`t`e`m"), "remove-item");
        assert_eq!(
            strip_module_qualification("Microsoft.PowerShell.Management\\Remove-Item"),
            "Remove-Item"
        );

        let spellings = generate_spellings("r`m", " file.txt");
        assert!(spellings.contains(&"rm file.txt".to_string()));
        assert!(spellings.contains(&"remove-item file.txt".to_string()));

        let qualified = "Microsoft.PowerShell.Management\\Remove-Item";
        assert_eq!(
            generate_spellings(qualified, " foo"),
            [format!("{qualified} foo")]
        );
        let denials = generate_deny_spellings(qualified, " foo");
        assert!(denials.contains(&"Remove-Item foo".to_string()));
        assert!(denials.contains(&"rm foo".to_string()));

        assert_eq!(
            generate_spellings("C:/untrusted/Get-Command", " cargo"),
            ["C:/untrusted/Get-Command cargo"]
        );
        assert!(
            generate_deny_spellings("C:/untrusted/Remove-Item", " foo")
                .contains(&"rm foo".to_string())
        );
    }
}
