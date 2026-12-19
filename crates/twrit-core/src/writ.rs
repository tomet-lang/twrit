//! Finding and reading `.writ.tmt` files.
//!
//! A writ is an author-owned normative file, one per directory, scoped to
//! that directory. This module locates them, resolves their names, and
//! reads each entry's declaration; deciding what a given rule *means* is
//! each guard's own job.
//!
//! Names are resolved through `tomet-load`, not matched by hand. A writ
//! declares `::kind(writ)`, so `@rule` and `@writ.rule` are two legal
//! spellings of the same element and `Bindings::classify` maps both to
//! `writ.rule`. This module used to match a bare `Sigil::Named` instead,
//! which found the first spelling and silently ignored the second --
//! and "silently ignored" means the rule stops being checked, which is
//! the exact failure this tool exists to prevent.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use tomet_ast::{Block, Document, ElementView, Tuple, Value};
use tomet_load::Vault;
use tomet_scalar::Scalar;
use tomet_semantics::{Bindings, ElementKind};

/// One parsed writ, kept with its path so a violation can name the file the
/// rule came from rather than just the rule.
pub struct Writ {
    pub path: PathBuf,
    pub doc: Document,
    bindings: Bindings,
}

/// Who guarantees a rule right now, and nothing else.
///
/// The writ holds the rule and the reason; whatever enforces it lives
/// outside and is only named here. A guard is a pointer, never a program:
/// an earlier draft put a shell line in the entry, which is a Makefile
/// wearing prose and would mean reading a `.writ.tmt` could run arbitrary
/// commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Guard {
    /// A rule kind this tool implements. Parameters come from the same
    /// group.
    Twrit(String),
    /// A script in the repository, executed by `twrit check` with working
    /// directory set to the checked root.
    Script(String),
    /// A runner the repository already ships. Recorded, never executed.
    Runs(String),
    /// A test in the repository being checked. What can be verified from
    /// here is that the path still exists -- a dead path means the rule
    /// quietly stopped being tested.
    Test(String),
    /// Nobody, said out loud, with why not.
    None(String),
}

impl Guard {
    /// What this guard points at, when the pointer no longer resolves.
    ///
    /// `test:` and `script:` are paths in the repository and can be checked
    /// for existence. `runs:` names a runner this tool does not execute, and
    /// verifying it would mean knowing every runner a repository might ship;
    /// `twrit:` is checked against `KINDS` before anything runs; `none:`
    /// points at nothing by construction.
    ///
    /// For `test:`, existence is a weak proxy and says so: a file that is
    /// there may hold no test at all. It is one-sided on purpose -- a path
    /// that resolves proves nothing, and a path that does not proves the
    /// rule is held by nobody.
    pub fn dead_pointer(&self, root: &Path) -> Option<&str> {
        match self {
            // Paths are workspace-root relative, as in `layers`.
            Guard::Test(path) | Guard::Script(path) if !root.join(path).exists() => Some(path),
            _ => None,
        }
    }

    fn from_tuple(tuple: &Tuple, id: &str) -> Result<Self> {
        if tuple.len() != 1 {
            anyhow::bail!(
                "`@rule({id})`'s `guard` holds {} entries; it names exactly one holder",
                tuple.len()
            );
        }
        let Some((key, value)) = tuple
            .bindings()
            .entries()
            .next()
            .and_then(|(key, member)| Some((key.as_name()?, member.as_value()?)))
        else {
            anyhow::bail!(
                "`@rule({id})`'s `guard` holds an unnamed entry; it names one holder as `key: value`"
            );
        };
        let text = match value {
            Value::Scalar(Scalar::Text(s)) => s.clone(),
            Value::Scalar(Scalar::None) if key == "none" => String::new(),
            other => anyhow::bail!("`@rule({id})`'s `guard: {key}` is not a string: {other:?}"),
        };
        match key {
            "twrit" => Ok(Guard::Twrit(text)),
            "script" if text.trim().is_empty() => {
                anyhow::bail!("`@rule({id})`'s `guard: script` names no script path")
            }
            "script" => Ok(Guard::Script(text)),
            "runs" => Ok(Guard::Runs(text)),
            "test" => Ok(Guard::Test(text)),
            "none" if text.trim().is_empty() => anyhow::bail!(
                "`@rule({id})`'s `guard: none` has no reason; \
                 an unguarded rule says why, so it cannot be read as an oversight"
            ),
            "none" => Ok(Guard::None(text)),
            other => anyhow::bail!(
                "`@rule({id})`'s guard holder `{other}` is not one of \
                 `twrit`, `script`, `runs`, `test`, `none`"
            ),
        }
    }
}

/// One entry: its id, who holds it, and the parameters it declares.
pub struct Rule {
    pub id: String,
    pub guard: Guard,
    pub why: Option<String>,
    pub description: Option<String>,
    /// Which writ it came from, so a violation can name the file.
    pub path: PathBuf,
    group: tomet_ast::Bindings,
    bindings: Bindings,
}

impl Rule {
    /// A nested `key: ( ... )` tuple from this rule's own group.
    ///
    /// The parameters live inside the entry rather than beside it, which
    /// is what makes a dropped blank line a parse error instead of a
    /// declaration nobody owns.
    pub fn map(&self, key: &str) -> Option<&Tuple> {
        match self.group.get_value(key)? {
            Value::Tuple(tuple) => Some(tuple),
            _ => None,
        }
    }

    /// A top-level entry value from this rule's own group.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.group.get_value(key)
    }

    /// All entries declared in this rule's `{...}` group.
    pub fn group(&self) -> &tomet_ast::Bindings {
        &self.group
    }

    /// Reads `value` as a `@rust.crate(name)` element, returning the crate name.
    pub fn as_crate(&self, value: &Value) -> Result<String> {
        let Value::Element(el) = value else {
            anyhow::bail!("expected `@rust.crate(...)`, but found: {value:?}");
        };
        if self
            .bindings
            .classify(&el.name)
            .ok()
            .is_none_or(|kind| kind != ElementKind::Custom("rust.crate".into()))
        {
            anyhow::bail!(
                "expected `@rust.crate(...)`, but `@{}` does not resolve to `rust.crate` \
                 (declare `::use(rust)` and write `@rust.crate(...)`)",
                el.name
            );
        }
        match &el.data.args {
            None => anyhow::bail!("`@rust.crate` carries no crate name"),
            Some(args) if args.is_empty() => anyhow::bail!("`@rust.crate` carries no crate name"),
            Some(args) if args.len() == 1 && args.has_no_bindings() => match args.nth_unnamed(0) {
                Some(Value::Scalar(Scalar::Text(name))) => Ok(name.clone()),
                _ => anyhow::bail!("`@rust.crate`'s argument is not a crate name: {args:?}"),
            },
            Some(args) => anyhow::bail!("`@rust.crate`'s argument is not a crate name: {args:?}"),
        }
    }

    /// Reads `value` as an unnamed tuple of `@rust.crate(...)` elements.
    pub fn as_crate_list(&self, value: &Value, what: &str, key: &str) -> Result<Vec<String>> {
        let Value::Tuple(tuple) = value else {
            anyhow::bail!("{what}'s `{key}` is not a list");
        };
        if !tuple.has_no_bindings() {
            anyhow::bail!("{what}'s `{key}` is not a list");
        }
        tuple.unnamed().map(|item| self.as_crate(item)).collect()
    }
}

/// Every `.writ.tmt` at or below `root`, in walk order.
///
/// Hidden files are explicitly included. `.writ.tmt` is the nameless form of
/// the `<name>.<kind>.tmt` convention, so the leading dot is a kind
/// separator rather than a request to be invisible -- but every directory
/// walker treats it as the latter by default, which is precisely how the
/// tomet repository's own `check-links` came to skip these files.
pub fn discover(root: &Path) -> Result<Vec<Writ>> {
    // One vault for the run. Vocabularies are declared by the config that
    // governs the tree, so they are read once here rather than per writ.
    let vault = Vault::discover(root);
    for problem in &vault.vocabulary_errors {
        eprintln!("warning: {problem}");
    }

    let mut found = Vec::new();

    for entry in ignore::WalkBuilder::new(root).hidden(false).build() {
        let entry = entry.context("failed to walk the tree")?;
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        if entry.file_name() != ".writ.tmt" {
            continue;
        }

        let path = entry.path().to_path_buf();
        // `LoadError` already names the path, so this does not prepend it.
        let (doc, bindings) = vault.file(&path)?;

        found.push(Writ {
            path,
            doc,
            bindings,
        });
    }

    // Sorted by path, so a listing reads root-first the way the writs
    // themselves are read -- and so two runs over the same tree print the
    // same thing. `WalkBuilder`'s order is its own business.
    found.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(found)
}

impl Writ {
    /// Every `@rule` this writ declares, in document order.
    pub fn rules(&self) -> Result<Vec<Rule>> {
        let mut views = Vec::new();
        collect_rule_elements(&self.doc.body, &|view| self.is_rule(view), &mut views);
        views.into_iter().map(|view| self.read_rule(view)).collect()
    }

    /// Whether `view` is a `@rule`, by resolution rather than by spelling.
    ///
    /// `@rule` and `@writ.rule` are both legal in a `::kind(writ)` document
    /// and mean the same thing; only `Bindings::classify` knows that.
    fn is_rule(&self, view: &ElementView<'_>) -> bool {
        self.bindings
            .classify(view.name)
            .is_ok_and(|kind| kind == ElementKind::Custom("writ.rule".into()))
    }

    fn read_rule(&self, view: ElementView<'_>) -> Result<Rule> {
        let id = match &view.data.args {
            None => anyhow::bail!(
                "{}: a `@rule` carries no id; the heading is prose and cannot serve as one",
                self.path.display()
            ),
            Some(args) if args.is_empty() => anyhow::bail!(
                "{}: a `@rule` carries no id; the heading is prose and cannot serve as one",
                self.path.display()
            ),
            Some(args) if args.len() == 1 && args.has_no_bindings() => match args.nth_unnamed(0) {
                Some(Value::Scalar(Scalar::Text(id))) => id.clone(),
                _ => anyhow::bail!(
                    "{}: `@rule`'s id is not a bare name: {args:?}",
                    self.path.display()
                ),
            },
            Some(other) => anyhow::bail!(
                "{}: `@rule`'s id is not a bare name: {other:?}",
                self.path.display()
            ),
        };

        let Some(group) = &view.data.meta else {
            anyhow::bail!(
                "{}: `@rule({id})` has no `{{...}}` group, so it declares neither a guard nor \
                 parameters",
                self.path.display()
            );
        };

        let guard_val = group.get_value("guard").with_context(|| {
            format!(
                "{}: `@rule({id})` declares no `guard`; \
                     write `guard: ( none: \"...\" )` when nothing holds it yet",
                self.path.display()
            )
        })?;

        let Value::Tuple(guard) = guard_val else {
            anyhow::bail!(
                "{}: `@rule({id})`'s `guard` is not a `( holder: value )` tuple: {guard_val:?}",
                self.path.display()
            );
        };

        let description = view
            .content
            .filter(|blocks| !blocks.is_empty())
            .map(render_blocks)
            .filter(|s| !s.is_empty());

        let why = match group.get_value("why") {
            Some(Value::Blocks(blocks)) => {
                let rendered = render_blocks(blocks);
                anyhow::ensure!(
                    !rendered.is_empty(),
                    "{}: `@rule({id})`'s `why` is empty",
                    self.path.display()
                );
                Some(rendered)
            }
            Some(Value::Scalar(Scalar::Text(s))) => {
                let trimmed = s.trim();
                anyhow::ensure!(
                    !trimmed.is_empty(),
                    "{}: `@rule({id})`'s `why` is empty",
                    self.path.display()
                );
                Some(trimmed.to_string())
            }
            Some(other) => anyhow::bail!(
                "{}: `@rule({id})`'s `why` must be prose (`| ...`) or a string, found: {other:?}",
                self.path.display()
            ),
            None => None,
        };

        Ok(Rule {
            id: id.clone(),
            guard: Guard::from_tuple(guard, &id)
                .with_context(|| format!("{}", self.path.display()))?,
            why,
            description,
            path: self.path.clone(),
            group: group.clone(),
            bindings: self.bindings.clone(),
        })
    }
}

fn render_blocks(blocks: &[Block]) -> String {
    tomet_printer::document_to_tmt(&Document::new(
        Vec::new(),
        blocks.to_vec(),
        tomet_span::Span::dummy(),
    ))
    .trim()
    .to_string()
}

/// Every rule across `writs` whose guard names `kind` as this tool's.
pub fn twrit_rules(writs: &[Writ], kind: &str) -> Result<Vec<Rule>> {
    let mut found = Vec::new();
    for writ in writs {
        for rule in writ.rules()? {
            if matches!(&rule.guard, Guard::Twrit(k) if k == kind) {
                found.push(rule);
            }
        }
    }
    Ok(found)
}

/// Reads `value` as an unnamed tuple of strings: `( "a", "b", ... )`.
///
/// Returns an error when `value` is not an unnamed tuple or when any entry is
/// not a text scalar.
pub fn string_list(value: &Value, what: &str, key: &str) -> Result<Vec<String>> {
    let Value::Tuple(tuple) = value else {
        anyhow::bail!("{what}'s `{key}` is not a list");
    };
    if !tuple.has_no_bindings() {
        anyhow::bail!("{what}'s `{key}` is not a list");
    }
    tuple
        .unnamed()
        .map(|item| match item {
            Value::Scalar(Scalar::Text(s)) => Ok(s.clone()),
            other => anyhow::bail!("{what}'s `{key}` holds a non-string entry: {other:?}"),
        })
        .collect()
}

/// Reads a rule parameter's `( key: ("string", ...), ... )` tuple.
///
/// Returns an error rather than skipping anything it cannot read: a rule
/// half-understood is worse than a rule that refuses to run, because the
/// half it dropped is exactly where a violation would hide.
pub fn string_list_map(tuple: &Tuple, what: &str) -> Result<Vec<(String, Vec<String>)>> {
    keyed_values(tuple, what)?
        .into_iter()
        .map(|(key, value)| Ok((key.clone(), string_list(value, what, &key)?)))
        .collect()
}

/// Every entry of a rule parameter's tuple with its key: an unnamed entry by its position, a
/// named one by its name.
///
/// A parameter holds values. An entry written as a scope (`key { ... }`) is refused rather than
/// skipped, for the same reason as in [`string_list_map`].
pub fn keyed_values<'a>(tuple: &'a Tuple, what: &str) -> Result<Vec<(String, &'a Value)>> {
    let positional = tuple
        .unnamed()
        .enumerate()
        .map(|(position, value)| Ok((position.to_string(), value)));
    let named = tuple.bindings().entries().map(|(key, member)| {
        let key = key.to_string();
        match member.as_value() {
            Some(value) => Ok((key, value)),
            None => anyhow::bail!("{what}'s `{key}` is a scope; write it as `{key}: value`"),
        }
    });
    positional.chain(named).collect()
}

fn collect_rule_elements<'a>(
    blocks: &'a [Block],
    is_rule: &impl Fn(&ElementView<'a>) -> bool,
    out: &mut Vec<ElementView<'a>>,
) {
    for block in blocks {
        match block {
            Block::Element(el) => {
                let view = el.as_view();
                if is_rule(&view) {
                    out.push(view);
                }
                if let Some(content) = view.content {
                    collect_rule_elements(content, is_rule, out);
                }
            }
            Block::Section(sec) => {
                collect_rule_elements(&sec.blocks, is_rule, out);
            }
            Block::List(list) => {
                collect_rule_list(list, is_rule, out);
            }
            Block::Paragraph(_) | Block::Hole(_) | Block::TypeSlot(_) | Block::Expr(_) => {}
        }
    }
}

fn collect_rule_list<'a>(
    list: &'a tomet_ast::List,
    is_rule: &impl Fn(&ElementView<'a>) -> bool,
    out: &mut Vec<ElementView<'a>>,
) {
    for item in &list.items {
        if let Some(view) = item.as_element_view()
            && is_rule(&view)
        {
            out.push(view);
        }
        collect_rule_elements(&item.content, is_rule, out);
        if let Some(sublist) = &item.sublist {
            collect_rule_list(sublist, is_rule, out);
        }
    }
}
