#![forbid(unsafe_code)]

//! Production Faust parser crate (`lrpar`/`lrlex`).
//!
//! # Source provenance (C++)
//! - `compiler/parser/faustparser.y`
//! - `compiler/parser/faustlexer.l`
//! - `compiler/errors/errormsg.hh` / `compiler/errors/errormsg.cpp` (`setDefProp`/`setUseProp`)
//! - `compiler/global.hh` (`gWaveForm`, `gResult`)
//!
//! # Current scope
//! - Provides `ParserCtx` for parser-local state and property hooks.
//! - Routes expression constructors through `boxes` over `tlib::TreeArena` (no parser-local stubs).
//!
//! # Integer literal convention
//! - Parser integer tokens are lowered to `boxes` integer nodes with `i32`
//!   semantic width.
//! - Token parsing wraps digit-by-digit into `i32` at the parser boundary
//!   (`i32_wrapping_from_str`), replicating the C++ parser's natural 32-bit
//!   `int` overflow instead of clamping or rejecting out-of-range literals.

use boxes::{BoxMatch, dump_box, match_box};
use cfgrammar::Span;
use diagnostics::codes;
use diagnostics::{
    Applicability, Diagnostic, DiagnosticBundle, DiagnosticCode, Label, LabelRole, LabelStyle,
    RelatedDiagnostic, SourceId, SourceKind, SourceMapBuilder, SourceRange, SourceSpan, Stage,
    SuggestedFix, TextEdit,
};
use lrlex::lrlex_mod;
use lrlex::{DefaultLexerTypes, LRNonStreamingLexerDef};
use lrpar::lrpar_mod;
use lrpar::{LexError, Lexeme, Lexer, NonStreamingLexer};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use tlib::{NodeKind, TreeArena, TreeId};

pub mod context;
pub mod metadata;
pub mod source_reader;

pub use context::{
    BoxOrigin, BoxOriginId, BoxOriginRole, BoxProvenance, LocatedBox, ParserCtx, SourceLocation,
    WidgetDeclaration,
};
pub use metadata::{CompilationMetadataKey, CompilationMetadataSnapshot, CompilationMetadataStore};
pub use source_reader::{
    ExpandedSource, FetchedSource, ImportCycleEdge, ImportSite, PrefetchedRemoteSourceBundle,
    PrefetchedRemoteSourceBundleError, RemoteFetchPolicy, RemoteFetchRequest,
    RemoteSourceCapability, RemoteSourceFetcher, SourceFetchError, SourceFetchErrorKind,
    SourceLineOrigin, SourceLocator, SourceReader, SourceReaderError, VirtualSourceMap,
    import_candidates,
};

/// Primitive operator family recognized directly by the parser.
#[derive(Clone, Copy, Debug)]
pub enum PrimitiveOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    And,
    Or,
    Xor,
    Lsh,
    Rsh,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    Pow,
    Delay,
    Delay1,
}

/// Mutable parser state threaded through grammar actions via `%parse-param`.
#[derive(Debug)]
pub struct ParseState {
    pub arena: TreeArena,
    pub ctx: ParserCtx,
    source_file: Box<str>,
    source_origins: Option<Vec<SourceLineOrigin>>,
    source_line_starts: Vec<usize>,
    metadata_store: CompilationMetadataStore,
    /// Name prefixing this file's metadata keys (`name/key`, `name/def:key`).
    ///
    /// C++ `declareMetadata` and `declareDefinitionMetadata`
    /// (`compiler/parser/sourcereader.cpp`) prefix with `FAUSTfilename`, the
    /// file name exactly as written in `import`/`library`/`component` (or on
    /// the command line for the master), never the resolved path. `None`
    /// falls back to the source identity.
    metadata_source: Option<Box<str>>,
}

impl ParseState {
    /// Creates parser state bound to one source file name/path.
    #[must_use]
    pub fn new(source_file: &str) -> Self {
        Self::new_with_origins_and_metadata(
            source_file,
            "",
            None,
            CompilationMetadataStore::new(source_file),
        )
    }

    /// Creates parser state bound to one source file and optional expanded-source origin map.
    #[must_use]
    pub fn new_with_origins(
        source_file: &str,
        input: &str,
        source_origins: Option<Vec<SourceLineOrigin>>,
    ) -> Self {
        Self::new_with_origins_and_metadata(
            source_file,
            input,
            source_origins,
            CompilationMetadataStore::new(source_file),
        )
    }

    /// Creates parser state bound to one source file, optional origin map, and
    /// one shared compilation-global metadata store.
    #[must_use]
    pub fn new_with_origins_and_metadata(
        source_file: &str,
        input: &str,
        source_origins: Option<Vec<SourceLineOrigin>>,
        metadata_store: CompilationMetadataStore,
    ) -> Self {
        Self {
            arena: TreeArena::new(),
            ctx: ParserCtx::new(),
            source_file: source_file.into(),
            source_origins,
            source_line_starts: compute_line_starts(input),
            metadata_store,
            metadata_source: None,
        }
    }

    /// Sets the name prefixing this file's metadata keys, see
    /// [`ParseState::metadata_source`]: the spelling of the `import`,
    /// `library` or `component` argument that loaded the file.
    pub(crate) fn set_metadata_source(&mut self, name: &str) {
        self.metadata_source = Some(strip_file_scheme(name).into());
    }

    /// Prefix of this file's metadata keys: the spelling recorded by
    /// [`ParseState::set_metadata_source`], else the source identity.
    fn metadata_prefix(&self) -> &str {
        self.metadata_source
            .as_deref()
            .unwrap_or(self.source_file.as_ref())
    }

    #[must_use]
    fn node_builder(&mut self) -> boxes::BoxBuilder<'_> {
        boxes::BoxBuilder::new(&mut self.arena)
    }

    /// Equivalent to parser-level `nil` list root in C++ actions.
    #[must_use]
    pub fn nil(&mut self) -> TreeId {
        self.arena.nil()
    }

    /// Equivalent to C++ `cons(head, tail)` in parser actions.
    #[must_use]
    pub fn cons(&mut self, head: TreeId, tail: TreeId) -> TreeId {
        self.arena.cons(head, tail)
    }

    /// Formats raw parser definitions into normalized Faust definition bodies.
    ///
    /// Source provenance (C++):
    /// - `compiler/parser/sourcereader.cpp`
    /// - `standardArgList`
    /// - `makeDefinition`
    /// - `formatDefinitions`
    /// - `addFunctionMetadata`
    ///
    /// Raw parser definitions are stored as `cons(name, cons(args, body))`, where:
    /// - `args == nil` means plain `name = body;`
    /// - non-`nil` `args` retains the parser arglist (reversed list convention)
    ///
    /// This pass groups same-name definitions and lowers them as C++ does:
    /// - one no-arg clause -> body
    /// - one standard identifier arglist -> nested `abstr`
    /// - one non-standard arglist -> `case` with one rule
    /// - multiple no-arg clauses -> parser error, because ordinary
    ///   definitions cannot be repeated
    /// - multiple clauses with parameters -> `case` pattern-matching
    ///   definition (all clauses must have the same arity and arity > 0)
    ///
    /// Import-file nodes are preserved structurally instead of being grouped or
    /// erased. This matches the C++ `formatDefinitions(...)` contract where
    /// `isImportFile(...)` entries survive normalization and are only expanded
    /// later by `SourceReader::expandList(...)`.
    ///
    /// The grouping key is the textual definition name, so repeated parser
    /// clauses for the same function are intentionally merged even if they were
    /// not adjacent in the raw parser list. This mirrors the C++ post-parse
    /// normalization stage rather than preserving raw syntactic order one node
    /// at a time.
    #[must_use]
    pub fn format_definitions(&mut self, defs: TreeId) -> TreeId {
        let mut grouped: BTreeMap<String, (TreeId, Vec<TreeId>)> = BTreeMap::new();
        let mut imports = Vec::new();
        let mut cursor = defs;

        while !self.arena.is_nil(cursor) {
            let Some(def) = self.arena.hd(cursor) else {
                self.ctx.error("invalid definition list cell");
                return self.nil();
            };
            if !self.arena.is_nil(def) {
                if matches!(match_box(&self.arena, def), boxes::BoxMatch::ImportFile(_)) {
                    imports.push(def);
                    cursor = self.arena.tl(cursor).unwrap_or_else(|| self.nil());
                    continue;
                }
                let Some((name, payload)) = self.definition_name_and_payload(def) else {
                    self.ctx.error("invalid definition node shape");
                    return self.nil();
                };
                let Some(key) = self.definition_name_key(name) else {
                    self.ctx.error("invalid definition name");
                    return self.nil();
                };
                // A definition error recovery made up: its error is reported.
                if key == RECOVERED_DEFINITION_NAME {
                    cursor = self.arena.tl(cursor).unwrap_or_else(|| self.nil());
                    continue;
                }
                grouped
                    .entry(key)
                    .and_modify(|(_, variants)| variants.push(payload))
                    .or_insert_with(|| (name, vec![payload]));
            }
            cursor = self.arena.tl(cursor).unwrap_or_else(|| self.nil());
        }

        let mut out = self.nil();
        for import in &imports {
            out = self.cons(*import, out);
        }
        for (_key, (name, variants_rev)) in grouped {
            // C++ `makeDefinition(symbol, variants)` rejects repeated
            // zero-arity variants before evaluation:
            //
            //   foo = 1;
            //   foo = 2;
            //
            // is a multiple-definition error, not a pattern-matching
            // definition. Only clauses with at least one parameter can be
            // grouped into `boxCase`. Keep this check here instead of relying
            // on `eval::bind_definitions`: `--dump-box` must fail too, exactly
            // like C++ Faust fails while formatting parser definitions.
            if variants_rev.len() > 1 && self.group_has_zero_arity_variants(&variants_rev) {
                self.report_zero_arity_redefinition(name, &variants_rev);
                return self.nil();
            } else {
                let formatted = self.make_definition_from_variants(name, &variants_rev);
                if self.arena.is_nil(formatted) {
                    continue;
                }
                out = self.cons(formatted, out);
            }
        }
        out
    }

    /// Prepends non-`nil` statement in parser list order.
    #[must_use]
    pub fn prepend_statement(&mut self, list: TreeId, stmt: TreeId) -> TreeId {
        if self.arena.is_nil(stmt) {
            list
        } else {
            self.arena.cons(stmt, list)
        }
    }

    /// Prepends statement only if C++ `variantlist` accepts current precision mode.
    #[must_use]
    pub fn prepend_statement_with_variant(
        &mut self,
        list: TreeId,
        variants: u8,
        stmt: TreeId,
    ) -> TreeId {
        if !self.ctx.accept_definition(variants) {
            return list;
        }
        self.prepend_statement(list, stmt)
    }

    /// Builds one definition node shape compatible with C++ parser (`cons(name, cons(args, expr))`).
    ///
    /// This raw shape is the parser-side interchange format consumed later by
    /// [`format_definitions`](Self::format_definitions). It is intentionally not
    /// the final semantic definition representation used by `eval`.
    #[must_use]
    pub fn make_definition(&mut self, name: TreeId, args: TreeId, expr: TreeId) -> TreeId {
        let pair = self.arena.cons(args, expr);
        self.arena.cons(name, pair)
    }

    /// Marks one recovered statement and returns `nil` placeholder.
    #[must_use]
    pub fn recovery_statement(&mut self, message: &str) -> TreeId {
        self.ctx.note_recovery();
        self.ctx.error(message);
        self.arena.nil()
    }

    /// Sets definition property at current cursor position.
    pub fn mark_def_at_cursor(&mut self, sym: TreeId) {
        self.ctx.set_def_prop_at_cursor(sym);
    }

    /// Builds the `boxIdent` of a definition name and notes that occurrence
    /// as the definition's location ([`ParserCtx::note_definition_name`]).
    #[must_use]
    pub fn definition_name_from_token<'lexer, 'input: 'lexer>(
        &mut self,
        lexer: &'lexer dyn NonStreamingLexer<'input, DefaultLexerTypes<u32>>,
        tok: Result<lrlex::DefaultLexeme<u32>, lrlex::DefaultLexeme<u32>>,
    ) -> TreeId {
        // lrpar hands a token its error recovery inserted as `Err`: the
        // definition it starts is a repair, not one the program wrote. Its
        // name is a symbol no lexeme can spell, so `format_definitions` drops
        // it, and it cannot collide with a real name: the repair `Insert
        // PROCESS` names it `process` otherwise, and two repaired statements
        // were "multiple definitions of symbol ''".
        if tok.is_err() {
            self.update_cursor_from_span(lexer, token_span(&tok));
            return self.node_builder().ident(RECOVERED_DEFINITION_NAME);
        }
        let ident = self.ident_from_token(lexer, tok, true);
        self.ctx.note_definition_name(ident);
        ident
    }

    /// Notes the occurrence of `sym` just read as a definition name.
    pub fn note_definition_name(&mut self, sym: TreeId) {
        self.ctx.note_definition_name(sym);
    }

    /// Builds `boxIdent` from a token and optionally marks use property.
    #[must_use]
    pub fn ident_from_token<'lexer, 'input: 'lexer>(
        &mut self,
        lexer: &'lexer dyn NonStreamingLexer<'input, DefaultLexerTypes<u32>>,
        tok: Result<lrlex::DefaultLexeme<u32>, lrlex::DefaultLexeme<u32>>,
        mark_use: bool,
    ) -> TreeId {
        let span = token_span(&tok);
        self.update_cursor_from_span(lexer, span);
        let ident = self.node_builder().ident(lexer.span_str(span));
        if mark_use {
            self.ctx.set_use_prop_at_cursor(ident);
        }
        ident
    }

    /// Builds one symbol tree from a token and optionally marks use property.
    #[must_use]
    pub fn symbol_from_token<'lexer, 'input: 'lexer>(
        &mut self,
        lexer: &'lexer dyn NonStreamingLexer<'input, DefaultLexerTypes<u32>>,
        tok: Result<lrlex::DefaultLexeme<u32>, lrlex::DefaultLexeme<u32>>,
        mark_use: bool,
    ) -> TreeId {
        let span = token_span(&tok);
        self.update_cursor_from_span(lexer, span);
        let sym = self.arena.symbol(lexer.span_str(span));
        if mark_use {
            self.ctx.set_use_prop_at_cursor(sym);
        }
        sym
    }

    /// Builds a raw symbol from one token text (used for `STRING`/`FSTRING` in foreign forms).
    #[must_use]
    pub fn raw_symbol_from_token<'lexer, 'input: 'lexer>(
        &mut self,
        lexer: &'lexer dyn NonStreamingLexer<'input, DefaultLexerTypes<u32>>,
        tok: Result<lrlex::DefaultLexeme<u32>, lrlex::DefaultLexeme<u32>>,
    ) -> TreeId {
        let span = token_span(&tok);
        self.update_cursor_from_span(lexer, span);
        self.arena.symbol(blank_control_chars(lexer.span_str(span)))
    }

    /// Builds type code node for foreign signatures (`int=0`, `float=1`, `any=2`).
    #[must_use]
    pub fn foreign_type_code(&mut self, code: i64) -> TreeId {
        self.arena.int(code)
    }

    /// Builds the 4-slot function name list used by C++ foreign signature encoding.
    #[must_use]
    pub fn foreign_name_slots(
        &mut self,
        n1: TreeId,
        n2: Option<TreeId>,
        n3: Option<TreeId>,
        n4: Option<TreeId>,
    ) -> TreeId {
        let nil = self.nil();
        let s2 = n2.unwrap_or(n1);
        let s3 = n3.unwrap_or(s2);
        let s4 = n4.unwrap_or(s3);
        let l3 = self.cons(s4, nil);
        let l2 = self.cons(s3, l3);
        let l1 = self.cons(s2, l2);
        self.cons(n1, l1)
    }

    /// Builds C++-shaped foreign signature list: `cons(ret_type, cons(names4, arg_types))`.
    #[must_use]
    pub fn foreign_signature(
        &mut self,
        ret_type: TreeId,
        names4: TreeId,
        arg_types: TreeId,
    ) -> TreeId {
        let payload = self.cons(names4, arg_types);
        self.cons(ret_type, payload)
    }

    /// Builds C++-equivalent foreign-function descriptor and wraps it as `boxFFun`.
    #[must_use]
    pub fn node_foreign_function(
        &mut self,
        signature: TreeId,
        incfile: TreeId,
        libfile: TreeId,
    ) -> TreeId {
        let ff = self.node_builder().ffunction(signature, incfile, libfile);
        self.node_builder().ffun(ff)
    }

    /// Builds one `nffunction` port group `[type, size]`: `size` stays an
    /// expression until evaluation reduces it to a constant.
    #[must_use]
    pub fn nforeign_group(&mut self, type_code: TreeId, size: TreeId) -> TreeId {
        let nil = self.nil();
        let tail = self.cons(size, nil);
        self.cons(type_code, tail)
    }

    /// Builds one `nffunction` signature `[outputs, names4, inputs]`, both
    /// group lists in declaration order.
    #[must_use]
    pub fn nforeign_signature(
        &mut self,
        outputs: TreeId,
        names4: TreeId,
        inputs: TreeId,
    ) -> TreeId {
        let nil = self.nil();
        let tail = self.cons(inputs, nil);
        let middle = self.cons(names4, tail);
        self.cons(outputs, middle)
    }

    /// Builds the `nffunction` descriptor and wraps it as its box.
    #[must_use]
    pub fn node_nforeign_function(
        &mut self,
        signature: TreeId,
        incfile: TreeId,
        libfile: TreeId,
    ) -> TreeId {
        let ff = self.node_builder().nffunction(signature, incfile, libfile);
        self.node_builder().nffun(ff)
    }

    /// Builds one `boxCase` after C++-style rule checks and pattern preparation.
    ///
    /// Checks:
    /// - non-empty rule list,
    /// - identical arity for all rules.
    ///
    /// Pattern preparation mirrors C++ `prepareRule(s)` behavior:
    /// only the left-hand side list is transformed recursively.
    #[must_use]
    pub fn node_case_checked(&mut self, rules: TreeId) -> TreeId {
        if self.arena.is_nil(rules) {
            self.ctx.error("a case expression can't be empty");
            return self.nil();
        }

        let Some(expected_arity) = self.case_rules_arity_reference(rules) else {
            self.ctx.error("invalid case rule list shape");
            return self.nil();
        };

        let mut mapped = Vec::new();
        let mut cursor = rules;
        while !self.arena.is_nil(cursor) {
            let Some(rule) = self.arena.hd(cursor) else {
                self.ctx.error("invalid case rule list cell");
                return self.nil();
            };
            let Some((lhs, rhs)) = self.pair_cell(rule) else {
                self.ctx.error("invalid case rule shape");
                return self.nil();
            };
            let Some(arity) = self.list_len(lhs) else {
                self.ctx.error("invalid case rule lhs list");
                return self.nil();
            };
            if arity != expected_arity {
                self.ctx
                    .error("inconsistent number of parameters in pattern-matching rule");
                return self.nil();
            }
            let lhs_prepared = self.prepare_pattern(lhs);
            mapped.push(self.cons(lhs_prepared, rhs));
            cursor = self.arena.tl(cursor).unwrap_or_else(|| self.nil());
        }

        let mut mapped_rules = self.nil();
        for rule in mapped.iter().rev() {
            mapped_rules = self.cons(*rule, mapped_rules);
        }
        self.node_builder().case(mapped_rules)
    }

    /// Equivalent to C++ `buildBoxAbstr(params, body)` for parser lambda forms.
    #[must_use]
    pub fn node_lambda(&mut self, params: TreeId, body: TreeId) -> TreeId {
        self.node_builder().build_abstr(params, body)
    }

    fn case_rules_arity_reference(&self, rules: TreeId) -> Option<usize> {
        let first_rule = self.arena.hd(rules)?;
        let (lhs, _rhs) = self.pair_cell(first_rule)?;
        self.list_len(lhs)
    }

    fn pair_cell(&self, pair: TreeId) -> Option<(TreeId, TreeId)> {
        let head = self.arena.hd(pair)?;
        let tail = self.arena.tl(pair)?;
        Some((head, tail))
    }

    fn list_len(&self, mut list: TreeId) -> Option<usize> {
        let mut n = 0usize;
        while !self.arena.is_nil(list) {
            let _head = self.arena.hd(list)?;
            list = self.arena.tl(list)?;
            n = n.saturating_add(1);
        }
        Some(n)
    }

    fn map_list_with(
        &mut self,
        mut list: TreeId,
        mut f: impl FnMut(&mut Self, TreeId) -> TreeId,
    ) -> TreeId {
        let mut items = Vec::new();
        while !self.arena.is_nil(list) {
            let Some(head) = self.arena.hd(list) else {
                break;
            };
            items.push(f(self, head));
            list = self.arena.tl(list).unwrap_or_else(|| self.nil());
        }
        let mut out = self.nil();
        for item in items.iter().rev() {
            out = self.cons(*item, out);
        }
        out
    }

    fn definition_name_and_payload(&self, def: TreeId) -> Option<(TreeId, TreeId)> {
        let name = self.arena.hd(def)?;
        let payload = self.arena.tl(def)?;
        Some((name, payload))
    }

    fn definition_name_key(&self, name: TreeId) -> Option<String> {
        match match_box(&self.arena, name) {
            boxes::BoxMatch::Ident(text) => Some(text.to_owned()),
            _ => match self.arena.kind(name) {
                Some(NodeKind::Symbol(text)) => Some(text.as_ref().to_owned()),
                _ => None,
            },
        }
    }

    fn definition_payload_parts(&self, payload: TreeId) -> Option<(TreeId, TreeId)> {
        let args = self.arena.hd(payload)?;
        let body = self.arena.tl(payload)?;
        Some((args, body))
    }

    fn standard_arg_list(&self, mut args: TreeId) -> bool {
        let mut seen = HashSet::new();
        while !self.arena.is_nil(args) {
            let Some(head) = self.arena.hd(args) else {
                return false;
            };
            let Some(name) = self.definition_name_key(head) else {
                return false;
            };
            if !seen.insert(name) {
                return false;
            }
            let Some(tail) = self.arena.tl(args) else {
                return false;
            };
            args = tail;
        }
        true
    }

    fn list_len_strict(&self, mut list: TreeId) -> Option<usize> {
        let mut len = 0usize;
        while !self.arena.is_nil(list) {
            let _ = self.arena.hd(list)?;
            list = self.arena.tl(list)?;
            len = len.saturating_add(1);
        }
        Some(len)
    }

    /// Returns true when a same-name definition group contains at least one
    /// plain `name = body;` clause.
    ///
    /// C++ uses the first variant's arity as the pattern-matching reference and
    /// errors when that arity is zero. Detecting any zero-arity variant here
    /// also catches mixed invalid forms such as `foo = 1; foo(x) = x;` before
    /// they can be lowered to a misleading `case`.
    fn group_has_zero_arity_variants(&self, variants_rev: &[TreeId]) -> bool {
        variants_rev.iter().any(|payload| {
            self.definition_payload_parts(*payload)
                .is_some_and(|(args, _)| self.arena.is_nil(args))
        })
    }

    /// Emits the parser diagnostic equivalent of C++ `printRedefinitionError`.
    ///
    /// C++ folds the conflicting clauses into the message text:
    ///
    /// ```text
    /// multiple definitions of symbol 'foo'
    /// foo = ...;
    /// foo = ...;
    /// ```
    ///
    /// The Rust diagnostic keeps the message to one line and moves the clauses
    /// into a typed `declarations` fact plus one label per declaration site, so
    /// a reader sees *where* each clause is and a tool does not have to split a
    /// multi-line message.
    ///
    /// `variants_rev` stores payloads in parser-list reverse order, so it is
    /// iterated in reverse to follow source order.
    fn report_zero_arity_redefinition(&mut self, name: TreeId, variants_rev: &[TreeId]) {
        let name_text = self
            .definition_name_key(name)
            .unwrap_or_else(|| "<invalid>".to_owned());
        let mut declarations = Vec::new();
        for payload in variants_rev.iter().rev() {
            let Some((args, body)) = self.definition_payload_parts(*payload) else {
                continue;
            };
            let parameters = tlib::list_to_vec(&self.arena, args)
                .unwrap_or_default()
                .into_iter()
                .rev()
                .map(|parameter| self.clause_text(parameter))
                .collect::<Vec<_>>();
            let body = self.clause_text(body);
            declarations.push(if parameters.is_empty() {
                format!("{name_text} = {body};")
            } else {
                format!("{name_text}({}) = {body};", parameters.join(", "))
            });
        }
        let sites = self.declaration_sites(name);
        self.ctx.error_conflicting_declarations(
            codes::PARSE_UNEXPECTED_TOKEN,
            &format!("multiple definitions of symbol '{name_text}'"),
            "duplicate-definition",
            &name_text,
            &sites,
            &declarations,
        );
    }

    fn clause_text(&self, node: TreeId) -> String {
        boxes::box_pp_bounded(&self.arena, node, 0, boxes::FloatSize::Double, 180)
            .unwrap_or_else(|_| dump_box(&self.arena, node))
    }

    /// Returns every recorded definition-side occurrence of one identifier, in
    /// source order.
    ///
    /// Hash-consing gives all occurrences of the same identifier one node, so
    /// the occurrence list recorded by the grammar actions is what distinguishes
    /// the participating declaration sites.
    fn declaration_sites(&self, name: TreeId) -> Vec<SourceLocation> {
        let mut sites = self
            .ctx
            .box_provenance()
            .origins_for(name)
            .iter()
            .filter_map(|id| self.ctx.box_provenance().get(*id))
            .filter(|origin| origin.role == BoxOriginRole::Definition)
            .map(|origin| origin.location.clone())
            .collect::<Vec<_>>();
        sites.dedup_by(|left, right| {
            left.file() == right.file() && left.line() == right.line() && left.col() == right.col()
        });
        sites
    }

    fn make_definition_from_variants(&mut self, name: TreeId, variants_rev: &[TreeId]) -> TreeId {
        let mut variants = variants_rev.iter().rev();
        let Some(first_payload) = variants.next().copied() else {
            self.ctx.error("definition group should not be empty");
            return self.nil();
        };
        let Some((first_args, first_body)) = self.definition_payload_parts(first_payload) else {
            self.ctx.error("invalid definition payload");
            return self.nil();
        };

        let formatted_expr = if variants_rev.len() == 1 {
            if self.arena.is_nil(first_args) {
                first_body
            } else if self.standard_arg_list(first_args) {
                self.node_builder().build_abstr(first_args, first_body)
            } else {
                let nil = self.nil();
                let rules = self.cons(first_payload, nil);
                self.node_case_checked(rules)
            }
        } else {
            let Some(expected_arity) = self.list_len_strict(first_args) else {
                self.ctx.error("invalid definition arglist");
                return self.nil();
            };
            let mut rules = self.nil();
            let mut prev_args = first_args;
            let mut prev_body = first_body;
            for payload in variants_rev.iter().rev() {
                let Some((args, body)) = self.definition_payload_parts(*payload) else {
                    self.ctx.error("invalid definition payload");
                    return self.nil();
                };
                let Some(arity) = self.list_len_strict(args) else {
                    self.ctx.error("invalid definition arglist");
                    return self.nil();
                };
                if arity != expected_arity {
                    self.ctx.error(&format!(
                        "inconsistent number of parameters in pattern-matching rule: previous arity {expected_arity}, got {arity}"
                    ));
                    let _ = (prev_args, prev_body, body);
                    return self.nil();
                }
                prev_args = args;
                prev_body = body;
                rules = self.cons(*payload, rules);
            }
            self.node_case_checked(rules)
        };

        let with_metadata = self.apply_declared_definition_metadata(name, formatted_expr);
        let nil = self.nil();
        self.make_definition(name, nil, with_metadata)
    }

    /// Reinjects parser-recorded `declare <def> <key> <value>;` entries like C++
    /// `addFunctionMetadata`.
    ///
    /// Source provenance (C++):
    /// - `compiler/parser/sourcereader.cpp`
    /// - `declareDefinitionMetadata`
    /// - `addFunctionMetadata`
    ///
    /// Mapping status: `adapted`.
    ///
    /// Rust intentionally keeps top-level `declare key value;` entries as
    /// parser-context metadata (`adapted` representation), while
    /// definition-scoped metadata is lowered into explicit `BOXMETADATA`
    /// wrappers so it survives parser-to-eval transport like the C++ pipeline.
    fn apply_declared_definition_metadata(&mut self, name: TreeId, expr: TreeId) -> TreeId {
        let Some(def_name) = self.definition_name_key(name) else {
            return expr;
        };

        let mut out = expr;
        let source_file = self.metadata_prefix().to_owned();
        let entries: Vec<(String, String)> = self
            .ctx
            .declared_definition_metadata()
            .iter()
            .filter(|(target, _, _)| target.as_ref() == def_name)
            .map(|(_, key, value)| (key.to_string(), value.to_string()))
            .collect();
        for (key, value) in entries {
            let full_key = format!("{source_file}/{def_name}:{key}");
            let key_node = self.arena.symbol(full_key);
            let value_node = self.arena.string_lit(value);
            let md_pair = self.cons(key_node, value_node);
            out = self.node_builder().metadata(out, md_pair);
        }
        out
    }

    /// Prepares one parser-side pattern using the same opacity boundary as C++ `preparePattern()`.
    ///
    /// Source provenance (C++):
    /// - `compiler/boxes/boxes.cpp`
    /// - `preparePattern(Tree box)`
    ///
    /// Mapping status: `1:1` semantics.
    ///
    /// The important parity point is not merely turning identifiers into
    /// `BOXPATVAR`, but doing so only through the same recursive subset as the
    /// C++ parser helper. Forms such as `abstr`, `access`, `component`,
    /// `environment`, `slot`, `symbolic`, and `case` stay opaque.
    fn prepare_pattern(&mut self, node: TreeId) -> TreeId {
        if matches!(self.arena.kind(node), Some(NodeKind::Cons)) {
            return self.map_list_with(node, |s, id| s.prepare_pattern(id));
        }

        match match_box(&self.arena, node) {
            BoxMatch::Ident(_) => self.node_builder().pattern_var(node),
            BoxMatch::Appl(fun, args) => {
                let mapped_args = self.map_list_with(args, |s, id| s.prepare_pattern(id));
                let mapped_fun = match match_box(&self.arena, fun) {
                    BoxMatch::Ident(_) => fun,
                    _ => self.prepare_pattern(fun),
                };
                self.node_builder().appl(mapped_fun, mapped_args)
            }
            BoxMatch::WithLocalDef(body, ldef) => {
                let prepared_body = self.prepare_pattern(body);
                self.node_builder().with_local_def(prepared_body, ldef)
            }
            BoxMatch::Seq(left, right) => {
                let prepared_left = self.prepare_pattern(left);
                let prepared_right = self.prepare_pattern(right);
                self.node_builder().seq(prepared_left, prepared_right)
            }
            BoxMatch::Split(left, right) => {
                let prepared_left = self.prepare_pattern(left);
                let prepared_right = self.prepare_pattern(right);
                self.node_builder().split(prepared_left, prepared_right)
            }
            BoxMatch::Merge(left, right) => {
                let prepared_left = self.prepare_pattern(left);
                let prepared_right = self.prepare_pattern(right);
                self.node_builder().merge(prepared_left, prepared_right)
            }
            BoxMatch::Par(left, right) => {
                let prepared_left = self.prepare_pattern(left);
                let prepared_right = self.prepare_pattern(right);
                self.node_builder().par(prepared_left, prepared_right)
            }
            BoxMatch::Rec(left, right) => {
                let prepared_left = self.prepare_pattern(left);
                let prepared_right = self.prepare_pattern(right);
                self.node_builder().rec(prepared_left, prepared_right)
            }
            BoxMatch::Route(n, m, route_spec) => {
                let prepared_n = self.prepare_pattern(n);
                let prepared_m = self.prepare_pattern(m);
                let prepared_route_spec = self.prepare_pattern(route_spec);
                self.node_builder()
                    .route(prepared_n, prepared_m, prepared_route_spec)
            }
            BoxMatch::IPar(index, count, body) => {
                let prepared_body = self.prepare_pattern(body);
                self.node_builder().ipar(index, count, prepared_body)
            }
            BoxMatch::ISeq(index, count, body) => {
                let prepared_body = self.prepare_pattern(body);
                self.node_builder().iseq(index, count, prepared_body)
            }
            BoxMatch::ISum(index, count, body) => {
                let prepared_body = self.prepare_pattern(body);
                self.node_builder().isum(index, count, prepared_body)
            }
            BoxMatch::IProd(index, count, body) => {
                let prepared_body = self.prepare_pattern(body);
                self.node_builder().iprod(index, count, prepared_body)
            }
            BoxMatch::Inputs(expr) => {
                let prepared_expr = self.prepare_pattern(expr);
                self.node_builder().inputs(prepared_expr)
            }
            BoxMatch::Outputs(expr) => {
                let prepared_expr = self.prepare_pattern(expr);
                self.node_builder().outputs(prepared_expr)
            }
            BoxMatch::CInputs(expr) => {
                let prepared_expr = self.prepare_pattern(expr);
                self.node_builder().cinputs(prepared_expr)
            }
            BoxMatch::COutputs(expr) => {
                let prepared_expr = self.prepare_pattern(expr);
                self.node_builder().coutputs(prepared_expr)
            }
            BoxMatch::CInput(index, expr) => {
                let prepared_index = self.prepare_pattern(index);
                let prepared_expr = self.prepare_pattern(expr);
                self.node_builder().cinput(prepared_index, prepared_expr)
            }
            BoxMatch::COutput(index, expr) => {
                let prepared_index = self.prepare_pattern(index);
                let prepared_expr = self.prepare_pattern(expr);
                self.node_builder().coutput(prepared_index, prepared_expr)
            }
            BoxMatch::VGroup(label, expr) => {
                let prepared_expr = self.prepare_pattern(expr);
                self.node_builder().vgroup(label, prepared_expr)
            }
            BoxMatch::HGroup(label, expr) => {
                let prepared_expr = self.prepare_pattern(expr);
                self.node_builder().hgroup(label, prepared_expr)
            }
            BoxMatch::TGroup(label, expr) => {
                let prepared_expr = self.prepare_pattern(expr);
                self.node_builder().tgroup(label, prepared_expr)
            }
            _ => node,
        }
    }

    /// Parses one integer literal token to `boxInt`.
    #[must_use]
    pub fn int_from_token<'lexer, 'input: 'lexer>(
        &mut self,
        lexer: &'lexer dyn NonStreamingLexer<'input, DefaultLexerTypes<u32>>,
        tok: Result<lrlex::DefaultLexeme<u32>, lrlex::DefaultLexeme<u32>>,
    ) -> TreeId {
        let span = token_span(&tok);
        self.update_cursor_from_span(lexer, span);
        if tok.is_err() {
            return self.node_builder().int(0);
        }
        let raw = lexer.span_str(span);
        if raw.bytes().all(|b| b.is_ascii_digit()) {
            self.node_builder().int(i32_wrapping_from_str(raw))
        } else {
            self.ctx
                .error_with_code(codes::PARSE_INVALID_LITERAL, "invalid INT literal");
            self.node_builder().int(0)
        }
    }

    /// Parses one float literal token to `boxReal`.
    #[must_use]
    pub fn float_from_token<'lexer, 'input: 'lexer>(
        &mut self,
        lexer: &'lexer dyn NonStreamingLexer<'input, DefaultLexerTypes<u32>>,
        tok: Result<lrlex::DefaultLexeme<u32>, lrlex::DefaultLexeme<u32>>,
    ) -> TreeId {
        let span = token_span(&tok);
        self.update_cursor_from_span(lexer, span);
        if tok.is_err() {
            return self.node_builder().real(0.0);
        }
        let raw = lexer.span_str(span);
        let normalized = raw.strip_suffix('f').unwrap_or(raw);
        match normalized.parse::<f64>() {
            Ok(value) => self.node_builder().real(value),
            Err(_) => {
                self.ctx
                    .error_with_code(codes::PARSE_INVALID_LITERAL, "invalid FLOAT literal");
                self.node_builder().real(0.0)
            }
        }
    }

    /// Parses one quoted string token, removes outer quotes and blanks its
    /// control characters (see `blank_control_chars`).
    #[must_use]
    pub fn uqstring_from_token<'lexer, 'input: 'lexer>(
        &mut self,
        lexer: &'lexer dyn NonStreamingLexer<'input, DefaultLexerTypes<u32>>,
        tok: Result<lrlex::DefaultLexeme<u32>, lrlex::DefaultLexeme<u32>>,
    ) -> TreeId {
        let span = token_span(&tok);
        self.update_cursor_from_span(lexer, span);
        let raw = lexer.span_str(span);
        let stripped = raw
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(raw);
        self.arena.string_lit(blank_control_chars(stripped))
    }

    fn string_node_text(&self, node: TreeId) -> Option<&str> {
        match self.arena.kind(node) {
            Some(NodeKind::StringLiteral(value)) => Some(value.as_ref()),
            Some(NodeKind::Symbol(value)) => Some(value.as_ref()),
            _ => None,
        }
    }

    /// Records one import statement and returns an explicit parser/import node.
    ///
    /// Source provenance (C++):
    /// - `compiler/boxes/boxes.cpp`
    /// - `importFile(Tree filename)`
    /// - `compiler/parser/sourcereader.cpp`
    /// - `formatDefinitions(Tree rldef)`
    ///
    /// Mapping status: `1:1`.
    ///
    /// Rust keeps `import("...")` as a structural node so later file-backed
    /// parsing and eval flows can expand imports from parsed definition trees
    /// like the C++ compiler, instead of depending on raw-source flattening.
    #[must_use]
    pub fn import_statement(&mut self, path_node: TreeId) -> TreeId {
        match self.string_node_text(path_node).map(str::to_owned) {
            Some(path) => {
                self.ctx.note_import(&path);
                self.node_builder().import_file(path_node)
            }
            None => {
                self.ctx
                    .error_with_code(codes::PARSE_INVALID_LITERAL, "invalid import path literal");
                self.nil()
            }
        }
    }

    /// Records one `declare key value;` statement and returns `nil`.
    #[must_use]
    pub fn declare_metadata_from_token<'lexer, 'input: 'lexer>(
        &mut self,
        lexer: &'lexer dyn NonStreamingLexer<'input, DefaultLexerTypes<u32>>,
        key_tok: Result<lrlex::DefaultLexeme<u32>, lrlex::DefaultLexeme<u32>>,
        value_node: TreeId,
    ) -> TreeId {
        let key_span = token_span(&key_tok);
        self.update_cursor_from_span(lexer, key_span);
        let key = lexer.span_str(key_span);
        match self.string_node_text(value_node).map(str::to_owned) {
            Some(value) => {
                self.ctx.note_declared_metadata(key, &value);
                let current_source = self.ctx.cursor().file().to_owned();
                let scope_name = self
                    .metadata_source
                    .as_deref()
                    .unwrap_or(current_source.as_str());
                self.metadata_store
                    .declare_top_level_as(&current_source, scope_name, key, &value);
            }
            None => self.ctx.error("invalid declare metadata value"),
        }
        self.nil()
    }

    /// Records one `declare def key value;` statement and returns `nil`.
    #[must_use]
    pub fn declare_definition_metadata_from_tokens<'lexer, 'input: 'lexer>(
        &mut self,
        lexer: &'lexer dyn NonStreamingLexer<'input, DefaultLexerTypes<u32>>,
        def_tok: Result<lrlex::DefaultLexeme<u32>, lrlex::DefaultLexeme<u32>>,
        key_tok: Result<lrlex::DefaultLexeme<u32>, lrlex::DefaultLexeme<u32>>,
        value_node: TreeId,
    ) -> TreeId {
        let def_span = token_span(&def_tok);
        self.update_cursor_from_span(lexer, def_span);
        let def = lexer.span_str(def_span);
        let key = lexer.span_str(token_span(&key_tok));
        match self.string_node_text(value_node).map(str::to_owned) {
            Some(value) => self.ctx.note_declared_definition_metadata(def, key, &value),
            None => self.ctx.error("invalid declare definition metadata value"),
        }
        self.nil()
    }

    /// Records one parsed documentation block and returns `nil`.
    #[must_use]
    pub fn doc_statement(&mut self) -> TreeId {
        self.ctx.note_doc_block();
        self.nil()
    }

    /// Records one parsed doc notice marker.
    pub fn note_doc_notice(&mut self) {
        self.ctx.note_doc_notice();
    }

    /// Records one parsed listing block.
    pub fn note_doc_listing(&mut self) {
        self.ctx.note_doc_listing();
    }

    /// Records one parsed `DOCCHAR`.
    pub fn note_doc_char(&mut self) {
        self.ctx.note_doc_char();
    }

    /// Records one parsed `<metadata>...</metadata>` tag content from `IDENT`.
    pub fn note_doc_metadata_tag_from_token<'lexer, 'input: 'lexer>(
        &mut self,
        lexer: &'lexer dyn NonStreamingLexer<'input, DefaultLexerTypes<u32>>,
        tag_tok: Result<lrlex::DefaultLexeme<u32>, lrlex::DefaultLexeme<u32>>,
    ) {
        let span = token_span(&tag_tok);
        self.update_cursor_from_span(lexer, span);
        self.ctx.note_doc_metadata_tag(lexer.span_str(span));
    }

    /// Updates listing dependencies switch.
    pub fn set_lst_dependencies(&mut self, value: bool) {
        self.ctx.set_lst_dependencies(value);
    }

    /// Updates listing mdoctags switch.
    pub fn set_lst_mdoctags(&mut self, value: bool) {
        self.ctx.set_lst_mdoctags(value);
    }

    /// Updates listing distributed switch.
    pub fn set_lst_distributed(&mut self, value: bool) {
        self.ctx.set_lst_distributed(value);
    }

    /// Appends one waveform numeric value in parse order.
    pub fn push_waveform_value(&mut self, value: TreeId) {
        self.ctx.push_waveform_value(value);
    }

    /// Builds `boxWaveform` from the accumulated parser waveform buffer and clears it.
    #[must_use]
    pub fn waveform_box_from_ctx(&mut self) -> TreeId {
        let values = self.ctx.take_waveform();
        self.node_builder().waveform(&values)
    }

    /// Builds `boxRoute(n,m,boxPar(boxInt(0),boxInt(0)))` like C++ fake-route form.
    #[must_use]
    pub fn route_box_default_spec(&mut self, n: TreeId, m: TreeId) -> TreeId {
        let z0 = self.node_builder().int(0);
        let z1 = self.node_builder().int(0);
        let fake = self.node_builder().par(z0, z1);
        self.node_builder().route(n, m, fake)
    }

    /// Parses one signed integer literal token to `boxInt`.
    #[must_use]
    pub fn signed_int_from_token<'lexer, 'input: 'lexer>(
        &mut self,
        lexer: &'lexer dyn NonStreamingLexer<'input, DefaultLexerTypes<u32>>,
        tok: Result<lrlex::DefaultLexeme<u32>, lrlex::DefaultLexeme<u32>>,
        sign: i64,
    ) -> TreeId {
        let span = token_span(&tok);
        self.update_cursor_from_span(lexer, span);
        if tok.is_err() {
            return self.node_builder().int(0);
        }
        let raw = lexer.span_str(span);
        if raw.bytes().all(|b| b.is_ascii_digit()) {
            // C++ does `-str2int(text)`: wrapping-parse unsigned digits, then negate.
            let unsigned_val = i32_wrapping_from_str(raw);
            let val = if sign < 0 {
                unsigned_val.wrapping_neg()
            } else {
                unsigned_val
            };
            self.node_builder().int(val)
        } else {
            self.ctx
                .error_with_code(codes::PARSE_INVALID_LITERAL, "invalid signed INT literal");
            self.node_builder().int(0)
        }
    }

    /// Parses one signed float literal token to `boxReal`.
    #[must_use]
    pub fn signed_float_from_token<'lexer, 'input: 'lexer>(
        &mut self,
        lexer: &'lexer dyn NonStreamingLexer<'input, DefaultLexerTypes<u32>>,
        tok: Result<lrlex::DefaultLexeme<u32>, lrlex::DefaultLexeme<u32>>,
        sign: f64,
    ) -> TreeId {
        let span = token_span(&tok);
        self.update_cursor_from_span(lexer, span);
        if tok.is_err() {
            return self.node_builder().real(0.0);
        }
        let raw = lexer.span_str(span);
        let normalized = raw.strip_suffix('f').unwrap_or(raw);
        match normalized.parse::<f64>() {
            Ok(value) => self.node_builder().real(value * sign),
            Err(_) => {
                self.ctx
                    .error_with_code(codes::PARSE_INVALID_LITERAL, "invalid signed FLOAT literal");
                self.node_builder().real(0.0)
            }
        }
    }

    /// Builds `boxPar(left, right)` and tags it with the operator token span.
    #[must_use]
    pub fn par_from_token<'lexer, 'input: 'lexer>(
        &mut self,
        lexer: &'lexer dyn NonStreamingLexer<'input, DefaultLexerTypes<u32>>,
        tok: Result<lrlex::DefaultLexeme<u32>, lrlex::DefaultLexeme<u32>>,
        left: TreeId,
        right: TreeId,
    ) -> TreeId {
        let node = self.node_builder().par(left, right);
        self.mark_use_from_token(lexer, tok, node)
    }

    /// Builds the unary minus `-x` as C++ does, `boxSeq(boxPar(0, x), Sub)`,
    /// tagged with the span of its `-` token so a later error on it (`-L.g`
    /// reads `(0 - L).g`) can point at it.
    #[must_use]
    pub fn unary_minus_from_token<'lexer, 'input: 'lexer>(
        &mut self,
        lexer: &'lexer dyn NonStreamingLexer<'input, DefaultLexerTypes<u32>>,
        tok: Result<lrlex::DefaultLexeme<u32>, lrlex::DefaultLexeme<u32>>,
        operand: TreeId,
    ) -> TreeId {
        let zero = self.node_builder().int(0);
        let node = self.binary_prim(zero, operand, PrimitiveOp::Sub);
        self.mark_use_from_token(lexer, tok, node)
    }

    /// Builds `boxSeq(left, right)` and tags it with the operator token span.
    #[must_use]
    pub fn seq_from_token<'lexer, 'input: 'lexer>(
        &mut self,
        lexer: &'lexer dyn NonStreamingLexer<'input, DefaultLexerTypes<u32>>,
        tok: Result<lrlex::DefaultLexeme<u32>, lrlex::DefaultLexeme<u32>>,
        left: TreeId,
        right: TreeId,
    ) -> TreeId {
        let node = self.node_builder().seq(left, right);
        self.mark_use_from_token(lexer, tok, node)
    }

    /// Builds `boxSplit(left, right)` and tags it with the operator token span.
    #[must_use]
    pub fn split_from_token<'lexer, 'input: 'lexer>(
        &mut self,
        lexer: &'lexer dyn NonStreamingLexer<'input, DefaultLexerTypes<u32>>,
        tok: Result<lrlex::DefaultLexeme<u32>, lrlex::DefaultLexeme<u32>>,
        left: TreeId,
        right: TreeId,
    ) -> TreeId {
        let node = self.node_builder().split(left, right);
        self.mark_use_from_token(lexer, tok, node)
    }

    /// Builds `boxMerge(left, right)` and tags it with the operator token span.
    #[must_use]
    pub fn merge_from_token<'lexer, 'input: 'lexer>(
        &mut self,
        lexer: &'lexer dyn NonStreamingLexer<'input, DefaultLexerTypes<u32>>,
        tok: Result<lrlex::DefaultLexeme<u32>, lrlex::DefaultLexeme<u32>>,
        left: TreeId,
        right: TreeId,
    ) -> TreeId {
        let node = self.node_builder().merge(left, right);
        self.mark_use_from_token(lexer, tok, node)
    }

    /// Builds `boxRec(left, right)` and tags it with the operator token span.
    #[must_use]
    pub fn rec_from_token<'lexer, 'input: 'lexer>(
        &mut self,
        lexer: &'lexer dyn NonStreamingLexer<'input, DefaultLexerTypes<u32>>,
        tok: Result<lrlex::DefaultLexeme<u32>, lrlex::DefaultLexeme<u32>>,
        left: TreeId,
        right: TreeId,
    ) -> TreeId {
        let node = self.node_builder().rec(left, right);
        self.mark_use_from_token(lexer, tok, node)
    }

    /// Encodes C++ infix primitive lowering: `a op b` -> `boxSeq(boxPar(a,b), boxOp())`.
    #[must_use]
    pub fn binary_prim(&mut self, left: TreeId, right: TreeId, op: PrimitiveOp) -> TreeId {
        let pair = self.node_builder().par(left, right);
        let prim = self.prim_box(op);
        self.node_builder().seq(pair, prim)
    }

    /// Encodes postfix primitive lowering: `a op` -> `boxSeq(a, boxOp())`.
    #[must_use]
    pub fn postfix_prim(&mut self, expr: TreeId, op: PrimitiveOp) -> TreeId {
        let prim = self.prim_box(op);
        self.node_builder().seq(expr, prim)
    }

    /// Equivalent to C++ `buildBoxAppl` prototype behavior (`boxAppl(fun, revarglist)`).
    #[must_use]
    pub fn apply_box(&mut self, fun: TreeId, rev_arg_list: TreeId) -> TreeId {
        self.node_builder().appl(fun, rev_arg_list)
    }

    /// Equivalent to C++ `boxAccess`.
    #[must_use]
    pub fn access_box(&mut self, expr: TreeId, ident: TreeId) -> TreeId {
        self.node_builder().access(expr, ident)
    }

    /// Equivalent to C++ `boxModifLocalDef`.
    #[must_use]
    pub fn modif_local_def_box(&mut self, expr: TreeId, defs: TreeId) -> TreeId {
        self.node_builder().modif_local_def(expr, defs)
    }

    fn prim_box(&mut self, op: PrimitiveOp) -> TreeId {
        match op {
            PrimitiveOp::Add => self.node_builder().add(),
            PrimitiveOp::Sub => self.node_builder().sub(),
            PrimitiveOp::Mul => self.node_builder().mul(),
            PrimitiveOp::Div => self.node_builder().div(),
            PrimitiveOp::Rem => self.node_builder().rem(),
            PrimitiveOp::And => self.node_builder().and(),
            PrimitiveOp::Or => self.node_builder().or(),
            PrimitiveOp::Xor => self.node_builder().xor(),
            PrimitiveOp::Lsh => self.node_builder().lsh(),
            PrimitiveOp::Rsh => self.node_builder().rsh(),
            PrimitiveOp::Lt => self.node_builder().lt(),
            PrimitiveOp::Le => self.node_builder().le(),
            PrimitiveOp::Gt => self.node_builder().gt(),
            PrimitiveOp::Ge => self.node_builder().ge(),
            PrimitiveOp::Eq => self.node_builder().eq(),
            PrimitiveOp::Ne => self.node_builder().ne(),
            PrimitiveOp::Pow => self.node_builder().pow(),
            PrimitiveOp::Delay => self.node_builder().delay(),
            PrimitiveOp::Delay1 => self.node_builder().delay1(),
        }
    }

    /// Records one written UI widget declaration and returns the widget node
    /// unchanged.
    ///
    /// The cursor is moved to the widget keyword first so the recorded location
    /// points at `hslider`/`vbargraph`/... rather than at whichever argument
    /// token the parser last consumed.
    fn record_widget_declaration<'lexer, 'input: 'lexer>(
        &mut self,
        lexer: &'lexer dyn NonStreamingLexer<'input, DefaultLexerTypes<u32>>,
        keyword: Result<lrlex::DefaultLexeme<u32>, lrlex::DefaultLexeme<u32>>,
        label: TreeId,
        node: TreeId,
    ) -> TreeId {
        let span = token_span(&keyword);
        self.update_cursor_from_span(lexer, span);
        let raw_label = self.string_node_text(label).unwrap_or_default().to_owned();
        self.ctx.record_widget_declaration(&raw_label);
        node
    }

    fn mark_use_from_token<'lexer, 'input: 'lexer>(
        &mut self,
        lexer: &'lexer dyn NonStreamingLexer<'input, DefaultLexerTypes<u32>>,
        tok: Result<lrlex::DefaultLexeme<u32>, lrlex::DefaultLexeme<u32>>,
        node: TreeId,
    ) -> TreeId {
        let span = token_span(&tok);
        self.update_cursor_from_span(lexer, span);
        self.ctx.set_use_prop_at_cursor(node);
        node
    }

    fn update_cursor_from_span<'lexer, 'input: 'lexer>(
        &mut self,
        _lexer: &'lexer dyn NonStreamingLexer<'input, DefaultLexerTypes<u32>>,
        span: Span,
    ) {
        let ((line, col), (end_line, end_col)) = self.span_line_col(span);
        if self.source_origins.is_none() {
            self.ctx.set_cursor_span(
                &self.source_file,
                u32::try_from(line).unwrap_or(u32::MAX),
                u32::try_from(col).unwrap_or(u32::MAX),
                u32::try_from(end_line).unwrap_or(u32::MAX),
                u32::try_from(end_col).unwrap_or(u32::MAX),
            );
            return;
        }

        let (file, mapped_line) = self.resolve_source_location(line);
        let (_, mapped_end_line) = self.resolve_source_location(end_line);
        let file_owned = file.to_string_lossy().into_owned();
        self.ctx.set_cursor_span(
            &file_owned,
            mapped_line,
            u32::try_from(col).unwrap_or(u32::MAX),
            mapped_end_line,
            u32::try_from(end_col).unwrap_or(u32::MAX),
        );
    }

    fn resolve_source_location(&self, line: usize) -> (std::path::PathBuf, u32) {
        if let Some(origins) = &self.source_origins
            && let Some(origin) = origins.get(line.saturating_sub(1))
        {
            return (origin.file.clone(), origin.line);
        }
        (
            std::path::PathBuf::from(self.source_file.as_ref()),
            u32::try_from(line).unwrap_or(u32::MAX),
        )
    }

    fn span_line_col(&self, span: Span) -> ((usize, usize), (usize, usize)) {
        (
            self.offset_line_col(span.start()),
            self.offset_line_col(span.end()),
        )
    }

    fn offset_line_col(&self, offset: usize) -> (usize, usize) {
        let line_idx = match self.source_line_starts.binary_search(&offset) {
            Ok(idx) => idx,
            Err(0) => 0,
            Err(idx) => idx.saturating_sub(1),
        };
        let line_start = self.source_line_starts[line_idx];
        (
            line_idx.saturating_add(1),
            offset.saturating_sub(line_start).saturating_add(1),
        )
    }
}

fn compute_line_starts(input: &str) -> Vec<usize> {
    let mut starts = vec![0];
    for (idx, byte) in input.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(idx.saturating_add(1));
        }
    }
    starts
}

/// Maps one lexer token (or lexer error token) to its raw span.
/// The span of a token, whether the lexer read it (`Ok`) or error recovery
/// inserted it (`Err`, lrpar's convention).
///
/// An inserted token has no text: the actions that read a literal's text
/// return their default value for one without a diagnostic, the syntax error
/// that made the insertion necessary being reported already. Which token the
/// recovery inserts is its choice, and one that changed from run to run: an
/// `invalid FLOAT literal` reported for an inserted `FLOAT` and not for an
/// inserted `INT` made the number of errors change with it.
/// The name of a definition whose name token error recovery inserted. No
/// identifier lexeme contains a NUL.
const RECOVERED_DEFINITION_NAME: &str = "\u{0}recovered";

fn token_span(tok: &Result<lrlex::DefaultLexeme<u32>, lrlex::DefaultLexeme<u32>>) -> Span {
    match tok {
        Ok(lexeme) | Err(lexeme) => lexeme.span(),
    }
}

/// Converts an `i64` to `i32` with Faust-style wrapping.
///
/// The C++ Faust parser uses a manual `str2int` that accumulates digits into
/// a 32-bit `int` via `result = result * 10 + digit`, which naturally wraps
/// on overflow.  We replicate the same digit-by-digit wrapping so that
/// literals like `2147483648` produce the same bit pattern (`-2147483648`).
fn i32_wrapping_from_str(raw: &str) -> i32 {
    let mut result: i32 = 0;
    for b in raw.bytes() {
        debug_assert!(b.is_ascii_digit(), "non-digit byte in integer literal");
        result = result.wrapping_mul(10).wrapping_add((b - b'0') as i32);
    }
    result
}

/// Executes one mutable operation against parser state passed through `%parse-param`.
pub fn with_state<T>(state: &RefCell<ParseState>, f: impl FnOnce(&mut ParseState) -> T) -> T {
    let mut state = state.borrow_mut();
    f(&mut state)
}

lrlex_mod!("grammar/faustlexer.l");
lrpar_mod!("grammar/faustparser.y");

/// One lexed token with normalized name/text/location information.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LexedToken {
    pub name: Box<str>,
    pub text: Box<str>,
    pub span: Span,
    pub start_line: u32,
    pub start_col: u32,
}

/// Full output of one parse invocation.
///
/// Keeps both structural parse artifacts and diagnostics so later compiler
/// stages can reuse one parse session without recomputing metadata.
#[derive(Debug)]
pub struct ParseOutput {
    /// Root box node of the parsed program, or `None` if parsing failed entirely.
    pub root: Option<TreeId>,
    /// Raw parser error strings collected during recovery.
    pub errors: Vec<String>,
    /// Structured diagnostics (errors, warnings, remarks) emitted by the parser.
    pub diagnostics: DiagnosticBundle,
    /// Deterministic snapshot of the compilation-global top-level metadata set.
    ///
    /// Source provenance (C++):
    /// - `compiler/parser/sourcereader.cpp`
    /// - `declareMetadata(Tree key, Tree value)`
    /// - `gGlobal->gMetaDataSet`
    ///
    /// Mapping status: `1:1` semantics, adapted representation.
    ///
    /// The parser still keeps local `ParserCtx` bookkeeping for diagnostics and
    /// structural tests, but this snapshot is the canonical session-wide view
    /// of top-level `declare key "value";` statements seen so far.
    ///
    /// Later compilation stages must prefer this snapshot over ad hoc parser
    /// cursor state when they need the aggregate metadata result of one whole
    /// parse/import session.
    pub compilation_metadata: CompilationMetadataSnapshot,
    /// Canonical source files consumed by parser input resolution.
    ///
    /// - For `parse_program(...)`, this list is empty because no filesystem import
    ///   resolution occurs in-memory.
    /// - For the import-expanding entry points ([`parse_file`],
    ///   [`parse_program_with_imports`]), this list contains the deterministic
    ///   recursive import expansion order from [`SourceReader`].
    ///
    /// This list is primarily an audit/debugging artifact: it records which
    /// concrete files contributed text to the parse and in which stable order.
    pub used_files: Vec<std::path::PathBuf>,
    /// Complete deterministic source visitation order.
    ///
    /// Unlike [`Self::used_files`], this includes HTTP(S) and virtual sources
    /// without encoding their identities as platform-dependent fake paths.
    pub used_sources: Vec<SourceLocator>,
    /// Parser context and arena retained for downstream structural checks.
    pub state: ParseState,
}

/// Returns the compiled Faust lexer definition (generated by `lrlex`).
///
/// Builds a fresh definition. The parsing path uses a process-wide cached one
/// (`shared_lexerdef`, private), from which the combined DFAs of the default
/// lexer are built.
#[must_use]
pub fn lexerdef() -> LRNonStreamingLexerDef<DefaultLexerTypes<u32>> {
    faustlexer_l::lexerdef()
}

/// Returns the process-wide Faust lexer definition.
///
/// Constructing it compiles the 128 rules of `faustlexer.l` into regex
/// automata, which measures at 2.3 ms — paid once per *file* parsed before
/// this cache, and a compilation parses ten of them for a two-line DSP that
/// imports `stdfaust.lib`. That was 23 ms of a 249 ms compile spent rebuilding
/// a constant.
///
/// Sharing is sound because the definition is immutable: `lexerdef.lexer(input)`
/// borrows it and keeps all mutable lexing state — position, start conditions
/// for the `comment`/`doc`/`lst` exclusive states — in the returned lexer. This
/// is not the arena-memo hazard of
/// `porting/eval-box-simplification-memoization-analysis-2026-08-06-en.md`:
/// nothing here is keyed by anything a compilation owns.
fn shared_lexerdef() -> &'static LRNonStreamingLexerDef<DefaultLexerTypes<u32>> {
    static LEXERDEF: std::sync::OnceLock<LRNonStreamingLexerDef<DefaultLexerTypes<u32>>> =
        std::sync::OnceLock::new();
    LEXERDEF.get_or_init(faustlexer_l::lexerdef)
}

/// Which lexing strategy `lex_stream` should use.
///
/// The parser lexes with [`LexerImpl::CombinedDfa`]; [`LexerImpl::PerRule`]
/// remains for [`lex_tokens`] and for the corpus differential between the two
/// token streams (`porting/lexer-combined-dfa-port-plan-2026-08-06-en.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LexerImpl {
    /// `lrlex`: one anchored regex per rule, all eligible ones run at every
    /// token start. O(tokens x rules).
    PerRule,
    /// One multi-pattern DFA per start condition. O(input bytes).
    CombinedDfa,
}

/// One lexeme, reduced to what the parser actually consumes.
///
/// Deliberately not [`LexedToken`]: that carries a resolved name and
/// line/column, which are derived. Equality of *these* triples is the property
/// a lexer replacement has to preserve, and comparing derived fields instead
/// would let a difference in the raw stream hide behind a shared derivation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawLexeme {
    pub tok_id: u32,
    pub start: usize,
    pub len: usize,
}

/// How a lex attempt ended.
///
/// Failures are part of the compared contract, not an absence of one: error
/// spans reach diagnostics that this project gates on, so a replacement that
/// gets every successful file right and reports failures one byte off is still
/// wrong.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LexOutcome {
    /// Lexing consumed the whole input.
    Complete(Vec<RawLexeme>),
    /// Lexing stopped; `error_at` is the byte offset of the failure, and the
    /// lexemes produced before it are kept for comparison.
    Failed {
        lexemes: Vec<RawLexeme>,
        error_at: usize,
    },
}

/// Lexes `input` with the requested strategy, returning the raw token stream.
///
/// # Errors
/// Never returns `Err`; a lex failure is reported as [`LexOutcome::Failed`] so
/// the failing position can be compared like any other observable.
#[must_use]
pub fn lex_stream(input: &str, impl_: LexerImpl) -> LexOutcome {
    match impl_ {
        // L0: both arms are `lrlex`, so the differential harness can be landed
        // and shown green against a known-identical pair before the new lexer
        // exists. A harness that first runs against a real change cannot
        // distinguish "the change is correct" from "the harness compares
        // nothing".
        LexerImpl::PerRule => lex_stream_per_rule(input),
        LexerImpl::CombinedDfa => lex_stream_combined(input),
    }
}

/// The combined multi-pattern automata, one per start condition.
///
/// Built once per process behind a `OnceLock`, like [`shared_lexerdef`].
struct CombinedDfas {
    /// Indexed by start-state id.
    states: Vec<StateDfa>,
    /// Token id for each rule index, `None` for rules that skip.
    tok_ids: Vec<Option<u32>>,
    /// `(target_state_id, operation)` for each rule index.
    targets: Vec<Option<(usize, lrlex::StartStateOperation)>>,
}

struct StateDfa {
    dfa: regex_automata::hybrid::dfa::DFA,
    /// Local `PatternID` to global rule index. Ascending, so the DFA's
    /// lowest-pattern-id tie-break is `lrlex`'s earliest-rule tie-break.
    rules: Vec<usize>,
}

/// Start conditions this implementation is known to handle.
///
/// `lrlex` does not expose `StartState::exclusive`, so eligibility for rules
/// with no explicit start states — which match only in *non-exclusive*
/// conditions — cannot be read from the API. It is derived here from the one
/// fact that is checked rather than assumed: `INITIAL` is inclusive and the
/// `%x` conditions are exclusive. If `faustlexer.l` ever declares a `%s`
/// (inclusive) condition, this list stops matching and the build fails loudly
/// instead of silently making that condition exclusive.
const KNOWN_START_CONDITIONS: [&str; 4] = ["INITIAL", "comment", "doc", "lst"];

fn shared_combined_dfas() -> &'static CombinedDfas {
    static DFAS: std::sync::OnceLock<CombinedDfas> = std::sync::OnceLock::new();
    DFAS.get_or_init(build_combined_dfas)
}

fn build_combined_dfas() -> CombinedDfas {
    use lrlex::LexerDef as _;
    use regex_automata::{MatchKind, hybrid::dfa::DFA};

    let def = shared_lexerdef();

    let names: Vec<&str> = def
        .iter_start_states()
        .map(lrlex::StartState::name)
        .collect();
    assert_eq!(
        names, KNOWN_START_CONDITIONS,
        "faustlexer.l declares start conditions this lexer was not written for; \
         `INITIAL` must be the only inclusive one (see KNOWN_START_CONDITIONS)"
    );

    let rules: Vec<_> = def.iter_rules().collect();

    // Name -> token id, recovered from the grammar. `Rule::tok_id` is not part
    // of lrlex's public API, but a named rule's id *is* the grammar's token
    // index — that is how `lrpar` matches the two — so inverting `token_epp`
    // recovers the same mapping rather than inventing a parallel one.
    //
    // `token_epp` panics past the last token instead of returning `None`, and
    // the grammar exports no count, so the scan stops as soon as every rule
    // name has been resolved. A build where some named rule has no grammar
    // token cannot lex at all under `lrlex` either — it would set that rule's
    // id to `None` — so the assertion below is the honest failure for it.
    let mut wanted: std::collections::HashSet<&str> =
        rules.iter().filter_map(|r| r.name()).collect();
    let mut tok_id_of_name: std::collections::HashMap<&str, u32> = std::collections::HashMap::new();
    let mut idx = 0u32;
    while !wanted.is_empty() {
        let name = faustparser_y::token_epp(cfgrammar::TIdx(idx));
        if let Some(name) = name {
            wanted.remove(name);
            tok_id_of_name.insert(name, idx);
        }
        idx += 1;
    }
    assert!(
        wanted.is_empty(),
        "lexer rules name tokens the grammar does not define: {wanted:?}"
    );
    let tok_ids = rules
        .iter()
        .map(|r| r.name().and_then(|n| tok_id_of_name.get(n).copied()))
        .collect();
    let targets = rules.iter().map(|r| r.target_state()).collect();

    let states = (0..names.len())
        .map(|state_id| {
            let exclusive = state_id != 0;
            let mut local = Vec::new();
            let mut pats = Vec::new();
            for (ridx, r) in rules.iter().enumerate() {
                let eligible = if r.start_states().is_empty() {
                    !exclusive
                } else {
                    r.start_states().contains(&state_id)
                };
                if eligible {
                    local.push(ridx);
                    pats.push(format!("(?:{})", r.re_str()));
                }
            }
            // The syntax flags must match the ones `lrlex` compiles its rules
            // with (`RegexOptions` in the generated lexer): `.` spans newlines,
            // `^`/`$` are per-line, and `\0…` is octal. Leaving them at the
            // defaults changed which rule matched at comment ends and made 46
            // library files diverge.
            let dfa = DFA::builder()
                .configure(DFA::config().match_kind(MatchKind::All))
                .syntax(
                    regex_automata::util::syntax::Config::new()
                        .dot_matches_new_line(true)
                        .multi_line(true)
                        .octal(true),
                )
                .build_many(&pats)
                .expect("faustlexer.l rules must compile into a multi-pattern DFA");
            StateDfa { dfa, rules: local }
        })
        .collect();

    CombinedDfas {
        states,
        tok_ids,
        targets,
    }
}

/// Lexes with one automaton per start condition.
///
/// Mirrors `lrlex`'s loop exactly — see
/// `porting/lexer-combined-dfa-port-plan-2026-08-06-en.md` §3.2 — with the
/// per-rule scan replaced by a single anchored search. `MatchKind::All` gives
/// the longest match and, on a tie, the lowest pattern id; patterns are added
/// in rule order, so that is `lrlex`'s "earliest rule wins".
fn lex_stream_combined(input: &str) -> LexOutcome {
    use lrlex::StartStateOperation;
    use regex_automata::{Anchored, Input};

    let dfas = shared_combined_dfas();
    let mut caches: Vec<_> = dfas.states.iter().map(|s| s.dfa.create_cache()).collect();
    let mut lexemes: Vec<RawLexeme> = Vec::new();
    // (repeat count, state id), mirroring lrlex's counted stack.
    let mut stack: Vec<(usize, usize)> = vec![(1, 0)];
    let mut at = 0usize;

    while at < input.len() {
        let Some(&(_, state_id)) = stack.last() else {
            return LexOutcome::Failed {
                lexemes,
                error_at: at,
            };
        };
        let sd = &dfas.states[state_id];
        let probe = Input::new(input)
            .span(at..input.len())
            .anchored(Anchored::Yes);
        // A zero-length match is not progress: `lrlex` requires `longest > 0`,
        // and accepting one here would loop forever. A cache error is a hard
        // failure, never a quiet fallback to a different match.
        let hit = match sd.dfa.try_search_fwd(&mut caches[state_id], &probe) {
            Ok(Some(h)) if h.offset() > at => h,
            _ => {
                return LexOutcome::Failed {
                    lexemes,
                    error_at: at,
                };
            }
        };
        let ridx = sd.rules[hit.pattern().as_usize()];
        let end = hit.offset();

        match dfas.tok_ids[ridx] {
            Some(tok_id) => lexemes.push(RawLexeme {
                tok_id,
                start: at,
                len: end - at,
            }),
            // Unnamed rules skip; a named rule with no token id is an error,
            // exactly as in `lrlex`.
            None if shared_lexerdef_rule_is_anonymous(ridx) => {}
            None => {
                return LexOutcome::Failed {
                    lexemes,
                    error_at: at,
                };
            }
        }

        if let Some((target, op)) = dfas.targets[ridx].as_ref() {
            let target = *target;
            if target >= dfas.states.len() {
                return LexOutcome::Failed {
                    lexemes,
                    error_at: at,
                };
            }
            match op {
                StartStateOperation::ReplaceStack => {
                    stack.clear();
                    stack.push((1, target));
                }
                StartStateOperation::Push => match stack.last_mut() {
                    Some((count, s)) if *s == target => *count += 1,
                    _ => stack.push((1, target)),
                },
                StartStateOperation::Pop => match stack.last_mut() {
                    Some((count, _)) if *count > 1 => *count -= 1,
                    Some(_) => {
                        stack.pop();
                        // `lrlex` refills with INITIAL rather than leaving the
                        // stack empty, so a `<-comment>` at depth one returns
                        // to INITIAL instead of failing on the next token.
                        // Only its loop shows this; the `.l` file does not.
                        if stack.is_empty() {
                            stack.push((1, 0));
                        }
                    }
                    None => {
                        return LexOutcome::Failed {
                            lexemes,
                            error_at: at,
                        };
                    }
                },
            }
        }
        at = end;
    }
    LexOutcome::Complete(lexemes)
}

/// Builds the `lrpar` lexer the parser consumes, using the combined DFA.
///
/// Only token *production* changes: spans, line/column and error recovery all
/// stay `lrlex`'s, because the result is handed back to `LRNonStreamingLexer`.
/// That keeps the surface the grammar sees identical by construction rather
/// than by reimplementation, and is why `lex_stream`'s differential over the
/// corpus is sufficient evidence for the whole change.
fn combined_lexer(input: &str) -> lrlex::LRNonStreamingLexer<'_, '_, DefaultLexerTypes<u32>> {
    use lrpar::Lexeme as _;
    let mut out: Vec<Result<lrlex::DefaultLexeme<u32>, lrlex::LRLexError>> = Vec::new();
    match lex_stream_combined(input) {
        LexOutcome::Complete(lexemes) => {
            out.extend(
                lexemes
                    .into_iter()
                    .map(|l| Ok(lrlex::DefaultLexeme::new(l.tok_id, l.start, l.len))),
            );
        }
        LexOutcome::Failed { lexemes, error_at } => {
            out.extend(
                lexemes
                    .into_iter()
                    .map(|l| Ok(lrlex::DefaultLexeme::new(l.tok_id, l.start, l.len))),
            );
            out.push(Err(lrlex::LRLexError::new(cfgrammar::Span::new(
                error_at, error_at,
            ))));
        }
    }
    lrlex::LRNonStreamingLexer::new(input, out, {
        let mut cache = cfgrammar::NewlineCache::new();
        cache.feed(input);
        cache
    })
}

/// Whether rule `ridx` produces no lexeme (its `.l` action is `;`).
fn shared_lexerdef_rule_is_anonymous(ridx: usize) -> bool {
    use lrlex::LexerDef as _;
    shared_lexerdef()
        .iter_rules()
        .nth(ridx)
        .is_some_and(|r| r.name().is_none())
}

fn lex_stream_per_rule(input: &str) -> LexOutcome {
    let lexerdef = shared_lexerdef();
    let lexer = lexerdef.lexer(input);
    let mut lexemes = Vec::new();
    for item in lexer.iter() {
        match item {
            Ok(lexeme) => lexemes.push(RawLexeme {
                tok_id: lexeme.tok_id(),
                start: lexeme.span().start(),
                len: lexeme.span().len(),
            }),
            Err(err) => {
                return LexOutcome::Failed {
                    lexemes,
                    error_at: err.span().start(),
                };
            }
        }
    }
    LexOutcome::Complete(lexemes)
}

/// Lexes `input` and returns named tokens with source locations.
pub fn lex_tokens(input: &str) -> Result<Vec<LexedToken>, String> {
    let lexerdef = shared_lexerdef();
    let lexer = lexerdef.lexer(input);
    let mut out = Vec::new();
    for item in lexer.iter() {
        let lexeme = item.map_err(|err| format!("lex error at span {:?}", err.span()))?;
        let name = faustparser_y::token_epp(cfgrammar::TIdx(lexeme.tok_id())).unwrap_or("<anon>");
        let span = lexeme.span();
        let ((line, col), _) = lexer.line_col(span);
        out.push(LexedToken {
            name: name.to_owned().into_boxed_str(),
            text: lexer.span_str(span).into(),
            span,
            start_line: u32::try_from(line).unwrap_or(u32::MAX),
            start_col: u32::try_from(col).unwrap_or(u32::MAX),
        });
    }
    Ok(out)
}

/// Optional inputs shared by every parser entry point.
///
/// Before 2026-08-18 the parser exposed fourteen entry points whose names
/// spelled out which optional arguments they carried — `_with_metadata`,
/// `_with_precision_and_metadata`, `_with_imports_and_precision_and_metadata`,
/// `_with_remote_imports_and_precision_and_metadata`, and so on across the
/// `parse_program` / `parse_file` / `parse_url` families. Each name was one
/// point in a combinatorial space, and a caller had to find the point matching
/// the arguments it happened to have.
///
/// The options travel in this struct instead, and the remaining entry points
/// name the *operation* — parse a string, expand a string's imports, read a
/// file, fetch a URL — because those genuinely differ: the in-memory no-import
/// parse cannot fail, while anything resolving imports returns
/// [`SourceReaderError`].
#[derive(Clone, Debug)]
pub struct ParseOptions {
    /// Shared top-level metadata store.
    ///
    /// `None` makes the entry point create a fresh store whose master source is
    /// the entry's own identity, which is what the short former variants did.
    pub metadata_store: Option<CompilationMetadataStore>,
    /// Faust precision variant, following the C++ parser convention:
    /// `1=single`, `2=double`, `3=quad`, `4=fixed`. Applied while parsing so
    /// definitions guarded by `singleprecision`/`doubleprecision` are selected
    /// correctly. Defaults to `1`.
    pub float_size: u8,
    /// Explicit import search paths, in precedence order.
    pub search_paths: Vec<std::path::PathBuf>,
    /// In-memory source bundle consulted before the filesystem.
    ///
    /// Used by embedded compiler services such as `faustwasm`, where the
    /// standard library set is embedded as logical assets rather than files.
    pub virtual_sources: VirtualSourceMap,
    /// Remote-source capability.
    ///
    /// Networking is impossible while this is `None`: a URL entry then yields
    /// the structured [`SourceReaderError::NetworkDisabled`] diagnostic instead
    /// of being mistaken for a filesystem path.
    pub remote: Option<RemoteSourceCapability>,
    /// Name prefixing the entry file's metadata keys when it is not the
    /// master (`name/key`, `name/def:key`).
    ///
    /// C++ prefixes with the file name as written in
    /// `library("...")`/`component("...")`; the evaluator passes that spelling
    /// here because it hands the parser the resolved path. `None` uses the
    /// entry name as given to the parse entry point.
    pub metadata_source_name: Option<String>,
}

impl Default for ParseOptions {
    fn default() -> Self {
        Self {
            metadata_store: None,
            float_size: 1,
            search_paths: Vec::new(),
            virtual_sources: VirtualSourceMap::default(),
            remote: None,
            metadata_source_name: None,
        }
    }
}

impl ParseOptions {
    /// Options carrying only an explicit precision.
    #[must_use]
    pub fn with_float_size(mut self, float_size: u8) -> Self {
        self.float_size = float_size;
        self
    }

    /// Options carrying an explicit shared metadata store.
    #[must_use]
    pub fn with_metadata_store(mut self, metadata_store: CompilationMetadataStore) -> Self {
        self.metadata_store = Some(metadata_store);
        self
    }

    /// Options carrying explicit import search paths.
    #[must_use]
    pub fn with_search_paths(mut self, search_paths: &[std::path::PathBuf]) -> Self {
        self.search_paths = search_paths.to_vec();
        self
    }

    /// Options consulting an in-memory source bundle before the filesystem.
    #[must_use]
    pub fn with_virtual_sources(mut self, virtual_sources: VirtualSourceMap) -> Self {
        self.virtual_sources = virtual_sources;
        self
    }

    /// Options permitting HTTP(S) fetches through the supplied capability.
    #[must_use]
    pub fn with_remote(mut self, remote: RemoteSourceCapability) -> Self {
        self.remote = Some(remote);
        self
    }

    /// Options naming the entry's metadata prefix, see
    /// [`ParseOptions::metadata_source_name`].
    #[must_use]
    pub fn with_metadata_source_name(mut self, name: impl Into<String>) -> Self {
        self.metadata_source_name = Some(name.into());
        self
    }

    /// Resolves the metadata store, creating the default one for `master` when
    /// the caller supplied none.
    fn metadata_store_or_default(&self, master: &str) -> CompilationMetadataStore {
        self.metadata_store
            .clone()
            .unwrap_or_else(|| CompilationMetadataStore::new(master))
    }

    /// Builds the source reader these options describe.
    fn reader(&self, virtual_sources: Option<VirtualSourceMap>) -> SourceReader {
        let reader = match virtual_sources {
            Some(bundle) => SourceReader::with_virtual_sources(self.search_paths.clone(), bundle),
            None => SourceReader::new(self.search_paths.clone()),
        };
        match self.remote.clone() {
            Some(remote) => {
                let (fetcher, policy) = remote.into_parts();
                reader.with_remote_fetcher(fetcher, policy)
            }
            None => reader,
        }
    }
}

/// Parses one Faust source string into a [`ParseOutput`].
///
/// This is the shorthand for the dominant case — in-memory text, no import
/// expansion — and is infallible by construction: with nothing to resolve there
/// is no [`SourceReaderError`] to report. Callers needing precision or a shared
/// metadata store use [`parse_program_with_options`].
#[must_use]
pub fn parse_program(input: &str, source_file: &str) -> ParseOutput {
    parse_program_with_options(input, source_file, &ParseOptions::default())
}

/// Parses one in-memory source without expanding imports, under explicit options.
///
/// Only [`ParseOptions::metadata_store`] and [`ParseOptions::float_size`] are
/// consulted: with no import expansion there is nothing for search paths, the
/// virtual bundle, or the remote capability to act on.
#[must_use]
pub fn parse_program_with_options(
    input: &str,
    source_file: &str,
    options: &ParseOptions,
) -> ParseOutput {
    parse_program_with_origins_and_precision(
        input,
        source_file,
        options.metadata_source_name.as_deref(),
        None,
        options.metadata_store_or_default(source_file),
        options.float_size,
        SourceKind::Memory,
    )
}

/// Parses one in-memory source and expands its imports structurally.
///
/// This is the source-string counterpart of [`parse_file`], used by embedded
/// compiler services such as `faustwasm` where the root DSP arrives as a string
/// while the standard library set is embedded in
/// [`ParseOptions::virtual_sources`].
///
/// When [`ParseOptions::remote`] is present and `source_file` is an absolute
/// HTTP(S) URL, that URL becomes the root identity and the base for relative
/// imports, and the supplied text is used as-is rather than fetched again.
///
/// # Errors
/// Returns [`SourceReaderError`] when an import cannot be located, read, or
/// fetched.
pub fn parse_program_with_imports(
    input: &str,
    source_file: &str,
    options: &ParseOptions,
) -> Result<ParseOutput, SourceReaderError> {
    // The remote-root branch stays gated on an actual remote capability so a
    // local caller whose source identity happens to parse as a URL keeps the
    // filesystem behaviour it had before the entry points were merged.
    let remote_root = options.remote.is_some()
        && url::Url::parse(source_file).is_ok_and(|url| matches!(url.scheme(), "http" | "https"));
    let bundle = if remote_root {
        options.virtual_sources.clone()
    } else {
        options
            .virtual_sources
            .with_source(PathBuf::from(source_file), input.to_owned())
    };
    let expander = StructuralImportExpander::new(
        options.reader(Some(bundle)),
        options.metadata_store_or_default(source_file),
        options.float_size,
    )
    .with_entry_metadata_name(options.metadata_source_name.as_deref(), source_file);
    if remote_root {
        expander.parse_supplied_remote_entry(source_file, input)
    } else {
        expander.parse_entry(Path::new(source_file))
    }
}

/// Reads a source file, parses each imported file as its own unit, then expands
/// import-file nodes structurally like the C++ compiler.
///
/// [`ParseOutput::used_files`] preserves the deterministic recursive structural
/// import visitation order. When [`ParseOptions::metadata_store`] is absent, a
/// fresh top-level store is created whose master source is the canonicalized
/// entry path, so imported files contribute scoped metadata relative to it.
///
/// # Errors
/// Returns [`SourceReaderError`] when the entry or an import cannot be located,
/// read, or fetched.
pub fn parse_file(
    path: &std::path::Path,
    options: &ParseOptions,
) -> Result<ParseOutput, SourceReaderError> {
    let master = path
        .canonicalize()
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned();
    StructuralImportExpander::new(
        options.reader(None),
        options.metadata_store_or_default(&master),
        options.float_size,
    )
    .with_entry_metadata_name(
        options.metadata_source_name.as_deref(),
        &path.to_string_lossy(),
    )
    .parse_entry(path)
}

/// Parses an HTTP(S) entry source and structurally expands its imports.
///
/// # Source provenance and adaptation
///
/// This is the policy-injected Rust counterpart of `SourceReader::parseFile`
/// plus `http_fetch` in C++ `compiler/parser/sourcereader.cpp`. Networking is
/// impossible unless [`ParseOptions::remote`] supplies a
/// [`RemoteSourceFetcher`]; without one this entry point returns the structured
/// [`SourceReaderError::NetworkDisabled`] diagnostic rather than treating the
/// URL as a filesystem path. Relative imports from a remote source are joined
/// with its final redirect URL; explicit local search paths retain their
/// existing precedence.
///
/// # Errors
/// Returns [`SourceReaderError`] when networking is disabled, or when the entry
/// or an import cannot be fetched.
pub fn parse_url(url: &str, options: &ParseOptions) -> Result<ParseOutput, SourceReaderError> {
    StructuralImportExpander::new(
        options.reader(None),
        options.metadata_store_or_default(url),
        options.float_size,
    )
    .with_entry_metadata_name(options.metadata_source_name.as_deref(), url)
    .parse_remote_entry(url)
}

/// The text of a lexing or parsing error, as lrpar's `LexParseError::pp`
/// renders it, with one difference: the repair sequences are listed in an
/// order that is the same at every parse.
///
/// lrpar deduplicates its repair sequences through a `HashSet` and sorts them
/// by their length only (`cpctplus::simplify_repairs`); the ties keep the
/// set's iteration order, which changes with every instance, and its own
/// documentation says so ("amongst ParseRepairs of the same rank, the ordering
/// is non-deterministic"). Rendered as lrpar renders them, one error listed
/// its sixty suggestions in another order at every parse. Here they are
/// ordered by the number of edits they make, then by their text: a total
/// order, and the cheapest repairs first as before.
fn render_lex_parse_error(
    error: &lrpar::LexParseError<u32, lrlex::DefaultLexerTypes<u32>>,
    lexer: &dyn lrpar::NonStreamingLexer<'_, lrlex::DefaultLexerTypes<u32>>,
    epp: &dyn Fn(cfgrammar::TIdx<u32>) -> Option<&'static str>,
) -> String {
    use std::fmt::Write as _;
    match error {
        lrpar::LexParseError::LexError(e) => {
            let ((line, col), _) = lexer.line_col(e.span());
            format!("Lexing error at line {line} column {col}.")
        }
        lrpar::LexParseError::ParseError(e) => {
            let ((line, col), _) = lexer.line_col(e.lexeme().span());
            let mut out = format!("Parsing error at line {line} column {col}.");
            if e.repairs().is_empty() {
                out.push_str(" No repair sequences found.");
                return out;
            }
            let mut sequences: Vec<(usize, String)> = e
                .repairs()
                .iter()
                .map(|sequence| (sequence.len(), render_repair_sequence(sequence, lexer, epp)))
                .collect();
            sort_repair_sequences(&mut sequences);
            out.push_str(" Repair sequences found:");
            let count = sequences.len();
            for (i, (_, text)) in sequences.iter().enumerate() {
                // right-aligned numbers, as lrpar pads them
                let padding = digits(count) - digits(i + 1) + 1;
                write!(out, "\n  {}{}: {text}", " ".repeat(padding), i + 1).ok();
            }
            out
        }
    }
}

/// Keep the recovery display order independent of lrpar's `HashSet` order.
fn sort_repair_sequences(sequences: &mut [(usize, String)]) {
    sequences.sort();
}

#[cfg(test)]
mod repair_order_tests {
    use super::sort_repair_sequences;

    #[test]
    fn shorter_repairs_come_first_and_equal_ones_read_alphabetically() {
        // lrpar may return no repairs when its 500 ms recovery budget expires.
        // Exercise our ordering with fixed sequences instead of timing recovery.
        let mut sequences = vec![
            (3, "Insert ABS, Shift 2, Insert RPAR".to_owned()),
            (2, "Insert RPAR, Insert ADD".to_owned()),
            (3, "Delete 2, Shift ;, Insert RPAR".to_owned()),
            (2, "Insert RPAR, Delete 2".to_owned()),
        ];
        sort_repair_sequences(&mut sequences);
        assert_eq!(
            sequences,
            [
                (2, "Insert RPAR, Delete 2".to_owned()),
                (2, "Insert RPAR, Insert ADD".to_owned()),
                (3, "Delete 2, Shift ;, Insert RPAR".to_owned()),
                (3, "Insert ABS, Shift 2, Insert RPAR".to_owned()),
            ]
        );
    }
}

/// The number of decimal digits of `n` minus one: lrpar's `log10 as usize`.
fn digits(n: usize) -> usize {
    (n as f64).log10() as usize
}

/// One repair sequence as lrpar words it: `Insert TOKEN`, `Delete text`
/// (consecutive deletions merged), `Shift text`, joined by `, `.
fn render_repair_sequence(
    sequence: &[lrpar::ParseRepair<lrlex::DefaultLexeme<u32>, u32>],
    lexer: &dyn lrpar::NonStreamingLexer<'_, lrlex::DefaultLexerTypes<u32>>,
    epp: &dyn Fn(cfgrammar::TIdx<u32>) -> Option<&'static str>,
) -> String {
    use lrpar::Lexeme as _;
    let mut parts = Vec::new();
    let mut i = 0;
    while i < sequence.len() {
        match sequence[i] {
            lrpar::ParseRepair::Delete(lexeme) => {
                // merged with the deletions that follow without a gap
                let mut j = i + 1;
                let mut last_end = lexeme.span().end();
                while let Some(lrpar::ParseRepair::Delete(next)) = sequence.get(j)
                    && next.span().start() == last_end
                {
                    last_end = next.span().end();
                    j += 1;
                }
                let text = lexer
                    .span_str(cfgrammar::Span::new(lexeme.span().start(), last_end))
                    .replace('\n', "\\n");
                parts.push(format!("Delete {text}"));
                i = j;
            }
            lrpar::ParseRepair::Insert(token) => {
                parts.push(format!("Insert {}", epp(token).unwrap_or("?")));
                i += 1;
            }
            lrpar::ParseRepair::Shift(lexeme) => {
                let text = lexer.span_str(lexeme.span()).replace('\n', "\\n");
                parts.push(format!("Shift {text}"));
                i += 1;
            }
        }
    }
    parts.join(", ")
}

#[derive(Clone, Debug, Default)]
struct ParseRecoveryDetails {
    expected_tokens: Vec<Box<str>>,
    /// The token each repair starts with: what can come next, where
    /// `expected_tokens` also holds what follows it.
    next_tokens: Vec<Box<str>>,
    unexpected_token: Option<Box<str>>,
    unambiguous_insert: Option<Box<str>>,
    /// `;` is one of the repairs and the statement ended on an earlier line:
    /// what the other repairs (a `[` of metadata) rarely mean.
    missing_semicolon: bool,
    typo_suggestion: Option<Box<str>>,
    opening_delimiter: Option<(usize, char)>,
    previous_token: Option<(usize, usize)>,
}

#[derive(Clone, Debug)]
struct EngineParseDiagnostic {
    code: DiagnosticCode,
    message: String,
    location: SourceLocation,
    span: Span,
    recovery: ParseRecoveryDetails,
}

fn parse_recovery_details(
    error: &lrpar::LexParseError<u32, lrlex::DefaultLexerTypes<u32>>,
    input: &str,
    lexer: &dyn lrpar::NonStreamingLexer<'_, lrlex::DefaultLexerTypes<u32>>,
) -> ParseRecoveryDetails {
    let lrpar::LexParseError::ParseError(error) = error else {
        return ParseRecoveryDetails::default();
    };
    let span = error.lexeme().span();
    let unexpected = input
        .get(span.start()..span.end())
        .filter(|token| !token.is_empty())
        .map(|token| token.into());
    let mut expected = Vec::<Box<str>>::new();
    let mut next_tokens = Vec::<Box<str>>::new();
    let mut singleton_inserts = Vec::new();
    for sequence in error.repairs() {
        if let Some(lrpar::ParseRepair::Insert(token)) = sequence.first()
            && let Some(name) = faustparser_y::token_epp(*token)
        {
            let name = normalize_expected_token(name);
            if !next_tokens.contains(&name) {
                next_tokens.push(name);
            }
        }
        if let [lrpar::ParseRepair::Insert(token)] = sequence.as_slice()
            && let Some(name) = faustparser_y::token_epp(*token)
        {
            singleton_inserts.push(normalize_expected_token(name));
        }
        for repair in sequence {
            if let lrpar::ParseRepair::Insert(token) = repair
                && let Some(name) = faustparser_y::token_epp(*token)
            {
                let name = normalize_expected_token(name);
                if !expected.contains(&name) {
                    expected.push(name);
                }
            }
        }
    }
    expected.sort();
    next_tokens.sort();
    let unambiguous_insert = singleton_inserts
        .first()
        .filter(|first| {
            singleton_inserts.len() == error.repairs().len()
                && singleton_inserts.iter().all(|item| item == *first)
        })
        .cloned();
    let typo_suggestion = unexpected.as_deref().and_then(|unexpected| {
        expected
            .iter()
            .filter(|candidate| {
                candidate
                    .chars()
                    .all(|ch| ch.is_ascii_alphabetic() || ch == '_')
                    && levenshtein_distance(unexpected, candidate) <= 2
            })
            .min_by_key(|candidate| levenshtein_distance(unexpected, candidate))
            .cloned()
    });
    let opening_delimiter = unambiguous_insert
        .as_deref()
        .and_then(closing_delimiter)
        .and_then(|opening| unmatched_opening_delimiter(input, span.start(), opening));
    let previous_token = previous_lexeme_range(lexer, span.start());
    let missing_semicolon = singleton_inserts.iter().any(|token| token.as_ref() == ";")
        && previous_token.is_some_and(|(_, end)| {
            input
                .get(end..span.start())
                .is_some_and(|gap| gap.contains('\n'))
        });
    ParseRecoveryDetails {
        expected_tokens: expected,
        next_tokens,
        unexpected_token: unexpected,
        unambiguous_insert,
        missing_semicolon,
        typo_suggestion,
        opening_delimiter,
        previous_token,
    }
}

/// The message of a syntax error, in the tokens of the language.
///
/// The repair sequences of lrpar name the tokens of the grammar (`Insert
/// ENDDEF`), up to sixty lines of them; they stay in `ParseOutput::errors`, and
/// the tokens in the facts of the diagnostic. The line and the column are in the
/// label, and in `--eval` the ones of the text would be those of the wrapper.
fn readable_parse_message(recovery: &ParseRecoveryDetails) -> String {
    const SHOWN: usize = 6;
    let found = recovery.unexpected_token.as_deref().map_or_else(
        || "unexpected end of input".to_owned(),
        |token| format!("unexpected `{}`", token.replace('\n', " ")),
    );
    let mut expected: Vec<String> = Vec::new();
    for token in &recovery.next_tokens {
        let shown = match token.as_ref() {
            "IDENT" => "a name".to_owned(),
            "STRING" | "FSTRING" => "a string".to_owned(),
            "INT" | "FLOAT" => "a number".to_owned(),
            other => format!("`{other}`"),
        };
        if !expected.contains(&shown) {
            expected.push(shown);
        }
    }
    match expected.as_slice() {
        [] => format!("syntax error: {found}"),
        [only] => format!("syntax error: {found}, expected {only}"),
        [first @ .., last] if expected.len() <= SHOWN => {
            format!(
                "syntax error: {found}, expected {} or {last}",
                first.join(", ")
            )
        }
        // nearly anything can come next: the list would say nothing
        _ => format!("syntax error: {found}"),
    }
}

/// The errors of `input` that a missing `;` does not explain.
///
/// lrpar repairs a missing `;` as it pleases, and when it opens a `[` instead
/// the end of the file gets an error of its own. So each `;` is inserted and the
/// text parsed again, and an error stays only if it stays there too: an insertion
/// ends a line and moves nothing after it, so positions can be compared. Errors of
/// a program without a missing `;` are left alone.
fn drop_cascaded_errors(
    errors: Vec<lrpar::LexParseError<u32, lrlex::DefaultLexerTypes<u32>>>,
    input: &str,
    lexer: &dyn lrpar::NonStreamingLexer<'_, lrlex::DefaultLexerTypes<u32>>,
    source_file: &str,
) -> Vec<lrpar::LexParseError<u32, lrlex::DefaultLexerTypes<u32>>> {
    const INSERTIONS: usize = 16;
    if errors.len() < 2 {
        return errors;
    }
    let first = parse_recovery_details(&errors[0], input, lexer);
    if !first.missing_semicolon {
        return errors;
    }
    let mut real = vec![parse_error_position(lexer, &errors[0])];
    let mut text = input.to_owned();
    let mut position = first.previous_token;
    for _ in 0..INSERTIONS {
        let Some((_, end)) = position else { break };
        text.insert(end, ';');
        let (positions, next) = parse_error_positions(&text, source_file);
        position = next;
        // Past a missing `;` the errors of this parse are not to be trusted either
        real.extend(
            positions
                .into_iter()
                .take(if position.is_some() { 1 } else { usize::MAX }),
        );
    }
    errors
        .into_iter()
        .filter(|error| real.contains(&parse_error_position(lexer, error)))
        .collect()
}

fn parse_error_position(
    lexer: &dyn lrpar::NonStreamingLexer<'_, lrlex::DefaultLexerTypes<u32>>,
    error: &lrpar::LexParseError<u32, lrlex::DefaultLexerTypes<u32>>,
) -> (usize, usize) {
    let span = match error {
        lrpar::LexParseError::LexError(e) => e.span(),
        lrpar::LexParseError::ParseError(e) => e.lexeme().span(),
    };
    lexer.line_col(span).0
}

type LineColumn = (usize, usize);
type ByteRange = (usize, usize);

/// Where the syntax errors of `text` are, and where its first error wants a `;`
/// if it does.
fn parse_error_positions(text: &str, source_file: &str) -> (Vec<LineColumn>, Option<ByteRange>) {
    let lexer = combined_lexer(text);
    let state = RefCell::new(ParseState::new_with_origins_and_metadata(
        source_file,
        text,
        None,
        CompilationMetadataStore::new(source_file),
    ));
    let (_, errors) = faustparser_y::parse(&lexer, &state);
    let positions = errors
        .iter()
        .map(|error| parse_error_position(&lexer, error))
        .collect();
    let next = errors
        .first()
        .map(|error| parse_recovery_details(error, text, &lexer))
        .filter(|details| details.missing_semicolon)
        .and_then(|details| details.previous_token);
    (positions, next)
}

fn normalize_expected_token(token: &str) -> Box<str> {
    let token = token.trim_matches(|ch| matches!(ch, '\'' | '"' | '`'));
    match token {
        "ENDDEF" => ";",
        "DEF" => "=",
        "LPAR" => "(",
        "RPAR" => ")",
        "LBRAQ" => "{",
        "RBRAQ" => "}",
        "LCROC" => "[",
        "RCROC" => "]",
        "PAR" => ",",
        "SEQ" => ":",
        "REC" => "~",
        "SPLIT" => "<:",
        "MIX" => ":>",
        "ADD" => "+",
        "SUB" => "-",
        "MUL" => "*",
        "DIV" => "/",
        "MOD" => "%",
        "FDELAY" => "@",
        "DELAY1" => "'",
        "AND" => "&",
        "OR" => "|",
        "LT" => "<",
        "LE" => "<=",
        "GT" => ">",
        "GE" => ">=",
        "EQ" => "==",
        "NE" => "!=",
        "LSH" => "<<",
        "RSH" => ">>",
        "ARROW" => "=>",
        "LAPPLY" => "->",
        "LAMBDA" => "\\",
        "POWOP" => "^",
        "DOT" => ".",
        "PROCESS" => "process",
        "WITH" => "with",
        "LETREC" => "letrec",
        "WHERE" => "where",
        "MEM" => "mem",
        "PREFIX" => "prefix",
        "INTCAST" => "int",
        "FLOATCAST" => "float",
        "NOTYPECAST" => "any",
        "RDTBL" => "rdtable",
        "RWTBL" => "rwtable",
        "SELECT2" => "select2",
        "SELECT3" => "select3",
        "FFUNCTION" => "ffunction",
        "NFFUNCTION" => "nffunction",
        "FCONSTANT" => "fconstant",
        "FVARIABLE" => "fvariable",
        "BUTTON" => "button",
        "CHECKBOX" => "checkbox",
        "VSLIDER" => "vslider",
        "HSLIDER" => "hslider",
        "NENTRY" => "nentry",
        "VGROUP" => "vgroup",
        "HGROUP" => "hgroup",
        "TGROUP" => "tgroup",
        "VBARGRAPH" => "vbargraph",
        "HBARGRAPH" => "hbargraph",
        "SOUNDFILE" => "soundfile",
        "ATTACH" => "attach",
        "MODULATE" => "minput",
        "ACOS" => "acos",
        "ASIN" => "asin",
        "ATAN" => "atan",
        "ATAN2" => "atan2",
        "COS" => "cos",
        "SIN" => "sin",
        "TAN" => "tan",
        "EXP" => "exp",
        "LOG" => "log",
        "LOG10" => "log10",
        "POWFUN" => "pow",
        "SQRT" => "sqrt",
        "ABS" => "abs",
        "MIN" => "min",
        "MAX" => "max",
        "FMOD" => "fmod",
        "REMAINDER" => "remainder",
        "FLOOR" => "floor",
        "CEIL" => "ceil",
        "RINT" => "rint",
        "ROUND" => "round",
        "XOR" => "xor",
        "ISEQ" => "seq",
        "IPAR" => "par",
        "ISUM" => "sum",
        "IPROD" => "prod",
        "INPUTS" => "inputs",
        "OUTPUTS" => "outputs",
        "CINPUTS" => "cinputs",
        "CINPUT" => "cinput",
        "COUTPUTS" => "coutputs",
        "COUTPUT" => "coutput",
        "FAUTODIFF" => "fad",
        "RAUTODIFF" => "rad",
        "ONDEMAND" => "ondemand",
        "SERIALIZEOUT" => "serializeout",
        "UPSAMPLING" => "upsampling",
        "DOWNSAMPLING" => "downsampling",
        "IMPORT" => "import",
        "COMPONENT" => "component",
        "LIBRARY" => "library",
        "ENVIRONMENT" => "environment",
        "WAVEFORM" => "waveform",
        "ROUTE" => "route",
        "ENABLE" => "enable",
        "CONTROL" => "control",
        "DECLARE" => "declare",
        "CASE" => "case",
        "ASSERTBOUNDS" => "assertbounds",
        "LOWEST" => "lowest",
        "HIGHEST" => "highest",
        "FLOATMODE" => "singleprecision",
        "DOUBLEMODE" => "doubleprecision",
        "QUADMODE" => "quadprecision",
        "FIXEDPOINTMODE" => "fixedpointprecision",
        _ => token,
    }
    .into()
}

fn build_engine_parse_diagnostics(
    errors: Vec<EngineParseDiagnostic>,
    source_id: SourceId,
    direct_source: bool,
    input: &str,
) -> Vec<Diagnostic> {
    let mut output: Vec<(Span, Diagnostic)> = Vec::new();
    for error in errors {
        let primary_span = SourceSpan::new(
            error.location.file(),
            error.location.line(),
            error.location.col(),
            error.location.end_line(),
            error.location.end_col(),
        );
        let mut diagnostic = Diagnostic::new(
            diagnostics::Severity::Error,
            Stage::Parser,
            error.code,
            error.message.clone(),
        )
        .with_category(diagnostics::DiagnosticCategory::UserCode)
        .with_detail_code("unexpected-token")
        .with_label(
            Label::new(
                LabelStyle::Primary,
                primary_span.clone(),
                "unexpected token",
            )
            .with_role(LabelRole::PrimaryCause),
        );
        if !error.recovery.expected_tokens.is_empty() {
            diagnostic = diagnostic.with_fact(
                "expected_tokens",
                error
                    .recovery
                    .expected_tokens
                    .iter()
                    .map(|token| token.to_string())
                    .collect::<Vec<_>>(),
            );
        }
        if let Some(unexpected) = &error.recovery.unexpected_token {
            diagnostic = diagnostic.with_fact("unexpected_token", unexpected.clone());
            // A foreign declaration where a statement starts, a definition's
            // name being expected: C++ rejects it too ("syntax error,
            // unexpected FFUNCTION"); say what to write instead.
            if matches!(unexpected.as_ref(), "ffunction" | "fconstant" | "fvariable")
                && error
                    .recovery
                    .expected_tokens
                    .iter()
                    .any(|token| token.as_ref() == "process")
            {
                diagnostic = diagnostic
                    .with_note(format!(
                        "rule: `{unexpected}(...)` is an expression, not a statement; a statement is a definition `name = expression;`, an import or a declaration"
                    ))
                    .with_help(format!(
                        "name it and use the name (`f = {unexpected}(...);`), or write it where a block diagram is expected (`process = {unexpected}(...);`)"
                    ));
            }
            // A name Faust C++ accepts but faust-rs reserves: the repair
            // sequences never say why the word cannot be a name. The error is
            // at the word itself (`rad = 2.0;`) or at the token after it,
            // when the parser took the word for its primitive and expected
            // `(` (`x * rad with …`).
            let reserved = Some(unexpected.as_ref())
                .filter(|word| faust_rs_reserved_word(word).is_some())
                .or_else(|| {
                    previous_word(input, error.span.start())
                        .filter(|word| faust_rs_reserved_word(word).is_some())
                });
            if let Some(word) = reserved
                && let Some((primitive, reference_reserves_it)) = faust_rs_reserved_word(word)
            {
                let unexpected = word;
                let cpp = if reference_reserves_it {
                    "the Faust C++ releases accept it as an identifier (the C++ reference branch of faust-rs reserves it too)"
                } else {
                    "Faust C++ accepts it as an identifier"
                };
                diagnostic = diagnostic
                    .with_note(format!(
                        "`{unexpected}` is a reserved word of faust-rs, the {primitive}; {cpp}"
                    ))
                    .with_help(format!(
                        "rename the definition and its uses, for instance to `{unexpected}_`"
                    ));
            }
            // `-max(1, 2)`: the unary minus of the grammar takes a name or a
            // number, never a primitive (C++ rejects it as well).
            if previous_char_is_minus(input, error.span.start())
                && unexpected
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.is_ascii_alphabetic())
                && unexpected
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            {
                diagnostic = diagnostic
                    .with_note(format!(
                        "rule: the unary `-` applies only to a name or a number (`-x`, `-2`), not to the primitive `{unexpected}`"
                    ))
                    .with_help(format!(
                        "subtract from zero: `0 - {unexpected}(...)`, in parentheses where the context needs them; `-({unexpected}(...))` would be the partial application `_ - {unexpected}(...)`"
                    ));
            }
        }

        if direct_source
            && let Some(insert) = &error.recovery.unambiguous_insert
            && matches!(insert.as_ref(), ";" | ")" | "]" | "}")
            && let Ok(offset) = u32::try_from(error.span.start())
        {
            diagnostic = diagnostic.with_fix(SuggestedFix {
                title: format!("insert `{insert}`").into(),
                applicability: Applicability::MachineApplicable,
                edits: vec![TextEdit {
                    range: SourceRange::new(source_id, offset, offset),
                    replacement: insert.clone(),
                }],
                explanation: Some("the parser found only this insertion repair".into()),
            });
            if insert.as_ref() == ";"
                && let Some((start, end)) = error.recovery.previous_token
                && let (Ok(start), Ok(end)) = (u32::try_from(start), u32::try_from(end))
            {
                let span = source_span_for_offsets(&primary_span, input, start, end);
                diagnostic = diagnostic.with_label(
                    Label::new(
                        LabelStyle::Secondary,
                        span,
                        "the previous statement may need `;`",
                    )
                    .with_role(LabelRole::PreviousToken),
                );
            }
            if let Some((opening, delimiter)) = error.recovery.opening_delimiter
                && let (Ok(start), Ok(end)) = (
                    u32::try_from(opening),
                    u32::try_from(opening + delimiter.len_utf8()),
                )
            {
                let span = source_span_for_offsets(&primary_span, input, start, end);
                diagnostic = diagnostic.with_label(
                    Label::new(
                        LabelStyle::Secondary,
                        span,
                        format!("`{delimiter}` opened here"),
                    )
                    .with_role(LabelRole::MatchingDelimiter),
                );
            }
        } else if let Some(insert) = &error.recovery.unambiguous_insert {
            diagnostic = diagnostic.with_help(format!("insert `{insert}` before this token"));
        } else if error.recovery.missing_semicolon
            && let Some((start, end)) = error.recovery.previous_token
        {
            let span = source_span_for_offsets(
                &primary_span,
                input,
                u32::try_from(start).unwrap_or(u32::MAX),
                u32::try_from(end).unwrap_or(u32::MAX),
            );
            diagnostic = diagnostic.with_label(
                Label::new(
                    LabelStyle::Secondary,
                    span,
                    "the previous statement may need `;`",
                )
                .with_role(LabelRole::PreviousToken),
            );
            if direct_source && let Ok(offset) = u32::try_from(end) {
                diagnostic = diagnostic.with_fix(SuggestedFix {
                    title: "insert `;` at the end of the previous statement".into(),
                    applicability: Applicability::MaybeIncorrect,
                    edits: vec![TextEdit {
                        range: SourceRange::new(source_id, offset, offset),
                        replacement: ";".into(),
                    }],
                    explanation: Some("the next statement starts on a new line".into()),
                });
            }
        }

        if direct_source
            && let Some(suggestion) = &error.recovery.typo_suggestion
            && let (Ok(start), Ok(end)) = (
                u32::try_from(error.span.start()),
                u32::try_from(error.span.end()),
            )
        {
            diagnostic = diagnostic
                .with_fact("suggested_token", suggestion.clone())
                .with_fix(SuggestedFix {
                    title: format!("replace with `{suggestion}`").into(),
                    applicability: Applicability::MaybeIncorrect,
                    edits: vec![TextEdit {
                        range: SourceRange::new(source_id, start, end),
                        replacement: suggestion.clone(),
                    }],
                    explanation: Some("closest token accepted by the grammar at this point".into()),
                });
        }

        if let Some((previous_span, previous)) = output.last_mut()
            && *previous_span == error.span
        {
            *previous = previous.clone().with_related(RelatedDiagnostic {
                code: error.code,
                message: error.message.into(),
                labels: vec![
                    Label::new(
                        LabelStyle::Secondary,
                        primary_span,
                        "additional parser recovery",
                    )
                    .with_role(LabelRole::DerivedFrom),
                ],
            });
        } else {
            output.push((error.span, diagnostic));
        }
    }
    output
        .into_iter()
        .map(|(_, diagnostic)| diagnostic)
        .collect()
}

fn source_span_for_offsets(
    reference: &SourceSpan,
    input: &str,
    start: u32,
    end: u32,
) -> SourceSpan {
    let (line, col) = line_col_for_offset(input, start as usize);
    let (end_line, end_col) = line_col_for_offset(input, end as usize);
    SourceSpan::new(reference.file.clone(), line, col, end_line, end_col)
}

fn line_col_for_offset(input: &str, offset: usize) -> (u32, u32) {
    let prefix = input.get(..offset).unwrap_or(input);
    let line =
        u32::try_from(prefix.bytes().filter(|byte| *byte == b'\n').count() + 1).unwrap_or(u32::MAX);
    let col = u32::try_from(prefix.rsplit('\n').next().unwrap_or("").chars().count() + 1)
        .unwrap_or(u32::MAX);
    (line, col)
}

fn closing_delimiter(token: &str) -> Option<char> {
    match token {
        ")" => Some('('),
        "]" => Some('['),
        "}" => Some('{'),
        _ => None,
    }
}

fn unmatched_opening_delimiter(input: &str, end: usize, wanted: char) -> Option<(usize, char)> {
    let mut stack = Vec::new();
    for (offset, ch) in input.get(..end)?.char_indices() {
        match ch {
            '(' | '[' | '{' => stack.push((offset, ch)),
            ')' | ']' | '}' => {
                let expected = match ch {
                    ')' => '(',
                    ']' => '[',
                    '}' => '{',
                    _ => unreachable!(),
                };
                if stack
                    .last()
                    .is_some_and(|(_, opening)| *opening == expected)
                {
                    stack.pop();
                }
            }
            _ => {}
        }
    }
    stack
        .into_iter()
        .rev()
        .find(|(_, opening)| *opening == wanted)
}

/// The words faust-rs reserves although Faust C++ accepts them as names:
/// what each one is, and whether the C++ reference branch of faust-rs
/// (`8eebea429`) reserves it too (the C++ releases do not).
fn faust_rs_reserved_word(word: &str) -> Option<(&'static str, bool)> {
    Some(match word {
        "fad" => (
            "forward-mode differentiation primitive `fad(expr, seeds)`",
            false,
        ),
        "rad" => (
            "reverse-mode differentiation primitive `rad(expr, seeds)`",
            false,
        ),
        "cinputs" => ("control-input primitive `cinputs(e)`", false),
        "cinput" => ("control-input primitive `cinput(i, e)`", false),
        "coutputs" => ("control-output primitive `coutputs(e)`", false),
        "coutput" => ("control-output primitive `coutput(i, e)`", false),
        "ondemand" => ("clock-domain primitive `ondemand(f)`", true),
        "upsampling" => ("clock-domain primitive `upsampling(f)`", true),
        "downsampling" => ("clock-domain primitive `downsampling(f)`", true),
        _ => return None,
    })
}

/// The identifier-like word that ends at the last non-blank character
/// before `end`, if that character ends one.
fn previous_word(input: &str, end: usize) -> Option<&str> {
    let (_, last_end) = previous_token_range(input, end)?;
    let prefix = input.get(..last_end)?;
    let start = prefix
        .char_indices()
        .rev()
        .take_while(|(_, ch)| ch.is_ascii_alphanumeric() || *ch == '_')
        .last()
        .map(|(index, _)| index)?;
    Some(&prefix[start..])
}

/// Whether the last non-blank character before `end` is a lone `-` (not the
/// end of `->`, `<-` or `--`).
fn previous_char_is_minus(input: &str, end: usize) -> bool {
    let Some((start, _)) = previous_token_range(input, end) else {
        return false;
    };
    input.get(start..=start) == Some("-")
        && !input
            .get(..start)
            .and_then(|before| before.chars().next_back())
            .is_some_and(|ch| matches!(ch, '-' | '<' | '>'))
}

/// The last token that ends by `end`. Unlike the text before `end`, this skips
/// comments, and a `;` written at the end of one would not count.
fn previous_lexeme_range(
    lexer: &dyn lrpar::NonStreamingLexer<'_, lrlex::DefaultLexerTypes<u32>>,
    end: usize,
) -> Option<(usize, usize)> {
    use lrpar::Lexeme as _;
    lexer
        .iter()
        .filter_map(Result::ok)
        .map(|lexeme| lexeme.span())
        .take_while(|span| span.end() <= end)
        .last()
        .map(|span| (span.start(), span.end()))
}

fn previous_token_range(input: &str, end: usize) -> Option<(usize, usize)> {
    let prefix = input.get(..end)?;
    let last = prefix
        .char_indices()
        .rev()
        .find(|(_, ch)| !ch.is_whitespace())?;
    Some((last.0, last.0 + last.1.len_utf8()))
}

fn levenshtein_distance(lhs: &str, rhs: &str) -> usize {
    let mut previous = (0..=rhs.chars().count()).collect::<Vec<_>>();
    for (row, left) in lhs.chars().enumerate() {
        let mut current = vec![row + 1];
        for (column, right) in rhs.chars().enumerate() {
            current.push(
                (current[column] + 1)
                    .min(previous[column + 1] + 1)
                    .min(previous[column] + usize::from(left != right)),
            );
        }
        previous = current;
    }
    previous.last().copied().unwrap_or(0)
}

/// Parses one in-memory source while preserving external line origins.
fn parse_program_with_origins_and_precision(
    input: &str,
    source_file: &str,
    metadata_source: Option<&str>,
    source_origins: Option<Vec<SourceLineOrigin>>,
    metadata_store: CompilationMetadataStore,
    float_size: u8,
    source_kind: SourceKind,
) -> ParseOutput {
    let direct_source = source_origins.is_none();
    let lexer = combined_lexer(input);
    let mut parse_state = ParseState::new_with_origins_and_metadata(
        source_file,
        input,
        source_origins,
        metadata_store,
    );
    if let Some(name) = metadata_source {
        parse_state.set_metadata_source(name);
    }
    parse_state.ctx.set_float_size(float_size);
    let state = RefCell::new(parse_state);
    let (root, errors) = faustparser_y::parse(&lexer, &state);
    let mut state = state.into_inner();
    let errors = drop_cascaded_errors(errors, input, &lexer, source_file);

    let mut rendered_errors = Vec::with_capacity(errors.len());
    let mut engine_diagnostics = Vec::with_capacity(errors.len());
    for err in errors {
        let span = match &err {
            lrpar::LexParseError::LexError(e) => e.span(),
            lrpar::LexParseError::ParseError(e) => e.lexeme().span(),
        };
        let ((line, col), (end_line, end_col)) = state.span_line_col(span);
        if state.source_origins.is_none() {
            state.ctx.set_cursor_span(
                &state.source_file,
                u32::try_from(line).unwrap_or(u32::MAX),
                u32::try_from(col).unwrap_or(u32::MAX),
                u32::try_from(end_line).unwrap_or(u32::MAX),
                u32::try_from(end_col).unwrap_or(u32::MAX),
            );
        } else {
            let (file, mapped_line) = state.resolve_source_location(line);
            let (_, mapped_end_line) = state.resolve_source_location(end_line);
            let file_owned = file.to_string_lossy().into_owned();
            state.ctx.set_cursor_span(
                &file_owned,
                mapped_line,
                u32::try_from(col).unwrap_or(u32::MAX),
                mapped_end_line,
                u32::try_from(end_col).unwrap_or(u32::MAX),
            );
        }
        let message = render_lex_parse_error(&err, &lexer, &faustparser_y::token_epp);
        let recovery = parse_recovery_details(&err, input, &lexer);
        engine_diagnostics.push(EngineParseDiagnostic {
            code: parser_code_for_lex_parse_error(&err),
            message: match err {
                lrpar::LexParseError::ParseError(_) => readable_parse_message(&recovery),
                lrpar::LexParseError::LexError(_) => message.clone(),
            },
            location: state.ctx.cursor().clone(),
            span,
            recovery,
        });
        state.ctx.note_engine_parse_error();
        rendered_errors.push(message);
    }

    let mut diagnostics = parser_ctx_to_bundle(&state.ctx);
    let mut sources = SourceMapBuilder::new();
    let source_id = sources.add(source_file, source_kind, input);
    let engine_diagnostics =
        build_engine_parse_diagnostics(engine_diagnostics, source_id, direct_source, input);
    diagnostics.extend(engine_diagnostics);
    diagnostics.set_source_map(sources.finish());

    ParseOutput {
        root,
        errors: rendered_errors,
        diagnostics,
        compilation_metadata: state.metadata_store.snapshot(),
        used_files: Vec::new(),
        used_sources: Vec::new(),
        state,
    }
}

/// Production structural import expander matching the C++ parser boundary.
///
/// Source provenance (C++):
/// - `compiler/parser/sourcereader.cpp`
/// - `SourceReader::getList(...)`
/// - `SourceReader::expandList(...)`
/// - `SourceReader::expandRec(...)`
///
/// Mapping status: `adapted`.
///
/// C++ parses each file into a definition list containing explicit
/// `importFile(...)` nodes, then expands those nodes structurally. Rust uses
/// the same semantic boundary here while keeping a Rust-native `ParseOutput`
/// transport and `TreeArena::clone_subtree_from(...)` to move imported
/// definitions across per-file arenas.
#[derive(Debug)]
struct StructuralImportExpander {
    reader: SourceReader,
    metadata_store: CompilationMetadataStore,
    used_files: Vec<PathBuf>,
    used_sources: Vec<SourceLocator>,
    active_stack: HashSet<SourceLocator>,
    active_paths: Vec<SourceLocator>,
    import_edges: Vec<LocatorImportEdge>,
    source_map: SourceMapBuilder,
    float_size: u8,
    /// Name prefixing the entry file's metadata keys: the caller's
    /// [`ParseOptions::metadata_source_name`], else the entry as given.
    entry_metadata_name: Option<String>,
}

#[derive(Clone, Debug)]
struct LocatorImportEdge {
    from: SourceLocator,
    to: SourceLocator,
    site: Option<ImportSite>,
}

struct ImportExpansionReports<'a> {
    errors: &'a mut Vec<String>,
    diagnostics: &'a mut DiagnosticBundle,
}

impl StructuralImportExpander {
    fn new(reader: SourceReader, metadata_store: CompilationMetadataStore, float_size: u8) -> Self {
        Self {
            reader,
            metadata_store,
            used_files: Vec::new(),
            used_sources: Vec::new(),
            active_stack: HashSet::new(),
            active_paths: Vec::new(),
            import_edges: Vec::new(),
            source_map: SourceMapBuilder::new(),
            float_size,
            entry_metadata_name: None,
        }
    }

    /// Names the entry's metadata prefix: `explicit` when the caller gave one
    /// (`library("x")` passes `x`), else `given`, the entry as the caller
    /// spelled it — C++ `FAUSTfilename` for the master document.
    fn with_entry_metadata_name(mut self, explicit: Option<&str>, given: &str) -> Self {
        self.entry_metadata_name = Some(explicit.unwrap_or(given).to_owned());
        self
    }

    fn parse_entry(self, entry: &Path) -> Result<ParseOutput, SourceReaderError> {
        let locator = self.reader.resolve_entry_locator(entry)?;
        self.parse_resolved_entry(locator)
    }

    fn parse_remote_entry(self, url: &str) -> Result<ParseOutput, SourceReaderError> {
        let locator = self.reader.resolve_remote_entry_locator(url)?;
        self.parse_resolved_entry(locator)
    }

    fn parse_supplied_remote_entry(
        self,
        url: &str,
        source: &str,
    ) -> Result<ParseOutput, SourceReaderError> {
        let locator = self.reader.resolve_remote_entry_locator(url)?;
        self.parse_supplied_entry(locator, source.to_owned())
    }

    fn parse_resolved_entry(
        mut self,
        requested: SourceLocator,
    ) -> Result<ParseOutput, SourceReaderError> {
        let (source, resolved) = self.reader.read_locator(&requested)?;
        self.parse_supplied_entry(resolved, source)
    }

    fn parse_supplied_entry(
        mut self,
        resolved: SourceLocator,
        source: String,
    ) -> Result<ParseOutput, SourceReaderError> {
        self.note_visit(&resolved);
        self.active_stack.insert(resolved.clone());
        self.active_paths.push(resolved.clone());

        let source_name = resolved.display_name();
        let source_kind = match &resolved {
            SourceLocator::File(_) => SourceKind::File,
            SourceLocator::Url(_) | SourceLocator::Virtual(_) => SourceKind::Memory,
        };
        self.source_map.add(
            locator_diagnostic_path(&resolved),
            source_kind,
            source.as_str(),
        );
        let mut output = parse_program_with_origins_and_precision(
            &source,
            &source_name,
            self.entry_metadata_name.as_deref(),
            None,
            self.metadata_store.clone(),
            self.float_size,
            source_kind,
        );
        let mut expanded_in_scope = HashSet::new();
        self.expand_imports_in_output(&mut output, &resolved, &mut expanded_in_scope)?;
        output.used_files = self.used_files;
        output.used_sources = self.used_sources;
        output.compilation_metadata = self.metadata_store.snapshot();
        self.active_stack.remove(&resolved);
        self.active_paths.pop();
        output
            .diagnostics
            .set_source_map(std::mem::take(&mut self.source_map).finish());
        Ok(output)
    }

    fn expand_imports_in_output(
        &mut self,
        output: &mut ParseOutput,
        current_file: &SourceLocator,
        expanded_in_scope: &mut HashSet<SourceLocator>,
    ) -> Result<(), SourceReaderError> {
        let Some(root) = output.root else {
            return Ok(());
        };
        let mut reports = ImportExpansionReports {
            errors: &mut output.errors,
            diagnostics: &mut output.diagnostics,
        };
        let expanded = self.expand_definition_list_in_arena(
            &mut output.state.arena,
            &mut output.state.ctx,
            root,
            current_file,
            expanded_in_scope,
            &mut reports,
        )?;
        output.root = Some(expanded);
        output.state.ctx.set_parse_result(expanded);
        Ok(())
    }

    fn expand_definition_list_in_arena(
        &mut self,
        arena: &mut TreeArena,
        ctx: &mut ParserCtx,
        mut defs: TreeId,
        current_file: &SourceLocator,
        expanded_in_scope: &mut HashSet<SourceLocator>,
        reports: &mut ImportExpansionReports<'_>,
    ) -> Result<TreeId, SourceReaderError> {
        let mut items = Vec::new();

        while !arena.is_nil(defs) {
            let Some(def) = arena.hd(defs) else {
                break;
            };
            match match_box(arena, def) {
                BoxMatch::ImportFile(filename) => {
                    if let Some(import_name) = string_node_text_from_arena(arena, filename) {
                        let Some(resolved_import) = self
                            .reader
                            .resolve_import_locator(import_name, current_file)?
                        else {
                            // Box nodes carry no source location, so recover the
                            // directive's span by re-scanning the file. Error
                            // path only.
                            let site = self
                                .reader
                                .read_locator(current_file)
                                .ok()
                                .map(|(text, _)| text)
                                .and_then(|text| ImportSite::locate_in(&text, import_name));
                            let mut searched: Vec<PathBuf> = Vec::new();
                            if let SourceLocator::File(path) | SourceLocator::Virtual(path) =
                                current_file
                                && let Some(dir) = path.parent()
                            {
                                searched.push(dir.to_path_buf());
                            }
                            searched.extend(self.reader.search_paths().iter().cloned());
                            return Err(SourceReaderError::UnresolvedImport {
                                name: import_name.into(),
                                from: locator_diagnostic_path(current_file),
                                site,
                                searched,
                            });
                        };

                        let site = self
                            .reader
                            .read_locator(current_file)
                            .ok()
                            .map(|(text, _)| text)
                            .and_then(|text| ImportSite::locate_in(&text, import_name));
                        let import_edge = LocatorImportEdge {
                            from: current_file.clone(),
                            to: resolved_import.clone(),
                            site,
                        };

                        if self.active_stack.contains(&resolved_import) {
                            return Err(SourceReaderError::ImportCycle {
                                path: locator_diagnostic_path(&resolved_import),
                                cycle: locator_import_cycle_from_stack(
                                    &self.active_paths,
                                    &self.import_edges,
                                    &resolved_import,
                                    Some(import_edge),
                                ),
                            });
                        }

                        if expanded_in_scope.insert(resolved_import.clone()) {
                            let (mut imported, final_locator) =
                                self.parse_single_source(&resolved_import, import_name)?;
                            let final_is_new = final_locator == resolved_import
                                || expanded_in_scope.insert(final_locator.clone());
                            if !final_is_new {
                                defs = arena.tl(defs).unwrap_or_else(|| arena.nil());
                                continue;
                            }
                            let final_edge = LocatorImportEdge {
                                to: final_locator.clone(),
                                ..import_edge
                            };
                            if self.active_stack.contains(&final_locator) {
                                return Err(SourceReaderError::ImportCycle {
                                    path: locator_diagnostic_path(&final_locator),
                                    cycle: locator_import_cycle_from_stack(
                                        &self.active_paths,
                                        &self.import_edges,
                                        &final_locator,
                                        Some(final_edge),
                                    ),
                                });
                            }
                            self.note_visit(&final_locator);
                            self.active_stack.insert(final_locator.clone());
                            self.active_paths.push(final_locator.clone());
                            self.import_edges.push(final_edge);
                            let expanded = (|| {
                                self.expand_imports_in_output(
                                    &mut imported,
                                    &final_locator,
                                    expanded_in_scope,
                                )?;
                                Ok(imported)
                            })();
                            self.import_edges.pop();
                            self.active_paths.pop();
                            self.active_stack.remove(&final_locator);
                            let imported: ParseOutput = expanded?;
                            reports.errors.extend(imported.errors.iter().cloned());
                            reports
                                .diagnostics
                                .extend(imported.diagnostics.as_slice().iter().cloned());
                            if let Some(imported_root) = imported.root {
                                let mut imported_defs = imported_root;
                                let mut imported_node_map = std::collections::HashMap::new();
                                while !imported.state.arena.is_nil(imported_defs) {
                                    let Some(imported_def) = imported.state.arena.hd(imported_defs)
                                    else {
                                        break;
                                    };
                                    let cloned = arena
                                        .clone_subtree_from(&imported.state.arena, imported_def);
                                    map_cloned_subtree_nodes(
                                        arena,
                                        cloned,
                                        &imported.state.arena,
                                        imported_def,
                                        &mut imported_node_map,
                                    );
                                    items.push(cloned);
                                    imported_defs = imported
                                        .state
                                        .arena
                                        .tl(imported_defs)
                                        .unwrap_or_else(|| imported.state.arena.nil());
                                }
                                ctx.import_box_provenance(&imported.state.ctx, &imported_node_map);
                            }
                        }
                    }
                }
                _ => items.push(self.rewrite_nested_imports(
                    arena,
                    ctx,
                    def,
                    current_file,
                    reports,
                )?),
            }

            defs = arena.tl(defs).unwrap_or_else(|| arena.nil());
        }

        let mut out = arena.nil();
        for item in items.iter().rev() {
            out = arena.cons(*item, out);
        }
        Ok(out)
    }

    fn rewrite_nested_imports(
        &mut self,
        arena: &mut TreeArena,
        ctx: &mut ParserCtx,
        id: TreeId,
        current_file: &SourceLocator,
        reports: &mut ImportExpansionReports<'_>,
    ) -> Result<TreeId, SourceReaderError> {
        // a deeply nested expression recurses here once per level
        tlib::on_deep_stack(|| match match_box(arena, id) {
            BoxMatch::WithLocalDef(body, defs) => {
                let body = self.rewrite_nested_imports(arena, ctx, body, current_file, reports)?;
                // Nested local-definition lists need their own duplicate-import
                // suppression scope. A library imported into one local
                // environment must not suppress the same library when it is
                // later imported into the surrounding top-level scope.
                let mut local_expanded = HashSet::new();
                let defs = self.expand_definition_list_in_arena(
                    arena,
                    ctx,
                    defs,
                    current_file,
                    &mut local_expanded,
                    reports,
                )?;
                Ok(boxes::BoxBuilder::new(arena).with_local_def(body, defs))
            }
            BoxMatch::ModifLocalDef(body, defs) => {
                let body = self.rewrite_nested_imports(arena, ctx, body, current_file, reports)?;
                let mut local_expanded = HashSet::new();
                let defs = self.expand_definition_list_in_arena(
                    arena,
                    ctx,
                    defs,
                    current_file,
                    &mut local_expanded,
                    reports,
                )?;
                Ok(boxes::BoxBuilder::new(arena).modif_local_def(body, defs))
            }
            BoxMatch::WithRecDef(body, defs1, defs2) => {
                let body = self.rewrite_nested_imports(arena, ctx, body, current_file, reports)?;
                let mut local_expanded_1 = HashSet::new();
                let defs1 = self.expand_definition_list_in_arena(
                    arena,
                    ctx,
                    defs1,
                    current_file,
                    &mut local_expanded_1,
                    reports,
                )?;
                let mut local_expanded_2 = HashSet::new();
                let defs2 = self.expand_definition_list_in_arena(
                    arena,
                    ctx,
                    defs2,
                    current_file,
                    &mut local_expanded_2,
                    reports,
                )?;
                Ok(boxes::BoxBuilder::new(arena).with_rec_def(body, defs1, defs2))
            }
            _ => {
                let Some(node) = arena.node(id).cloned() else {
                    return Ok(id);
                };
                if node.children.is_empty() {
                    return Ok(id);
                }

                let mut rewritten = Vec::with_capacity(node.children.len());
                let mut changed = false;
                for child in node.children.as_slice() {
                    let rewritten_child =
                        self.rewrite_nested_imports(arena, ctx, *child, current_file, reports)?;
                    changed |= rewritten_child != *child;
                    rewritten.push(rewritten_child);
                }
                if !changed {
                    return Ok(id);
                }

                let new_kind = match node.kind {
                    NodeKind::Tag(tag_id) => {
                        let tag_name = arena
                            .tag_name(tag_id)
                            .expect("rewritten tag id should resolve")
                            .to_owned();
                        NodeKind::Tag(arena.intern_tag(&tag_name))
                    }
                    other => other,
                };
                Ok(arena.intern(new_kind, &rewritten))
            }
        })
    }

    /// Parses one imported source; `import_name` is the `import("...")`
    /// argument as written, which prefixes the file's metadata keys.
    fn parse_single_source(
        &mut self,
        requested: &SourceLocator,
        import_name: &str,
    ) -> Result<(ParseOutput, SourceLocator), SourceReaderError> {
        let (source, resolved) = self.reader.read_locator(requested)?;
        let source_name = resolved.display_name();
        let source_kind = match &resolved {
            SourceLocator::Virtual(_) => SourceKind::VirtualLibrary,
            SourceLocator::File(_) => SourceKind::ImportedFile,
            SourceLocator::Url(_) => SourceKind::Memory,
        };
        self.source_map.add(
            locator_diagnostic_path(&resolved),
            source_kind,
            source.as_str(),
        );
        Ok((
            parse_program_with_origins_and_precision(
                &source,
                &source_name,
                Some(import_name),
                None,
                self.metadata_store.clone(),
                self.float_size,
                source_kind,
            ),
            resolved,
        ))
    }

    fn note_visit(&mut self, locator: &SourceLocator) {
        if !self.used_sources.iter().any(|existing| existing == locator) {
            self.used_sources.push(locator.clone());
        }
        if let SourceLocator::File(path) | SourceLocator::Virtual(path) = locator
            && !self.used_files.iter().any(|existing| existing == path)
        {
            self.used_files.push(path.clone());
        }
    }
}

/// Drops a leading `file://`, as C++ `SourceReader::parseFile` does to
/// `FAUSTfilename` before that name prefixes the file's metadata keys.
fn strip_file_scheme(name: &str) -> &str {
    name.strip_prefix("file://").unwrap_or(name)
}

fn locator_diagnostic_path(locator: &SourceLocator) -> PathBuf {
    match locator {
        SourceLocator::File(path) | SourceLocator::Virtual(path) => path.clone(),
        SourceLocator::Url(url) => PathBuf::from(url.as_str()),
    }
}

fn locator_import_cycle_from_stack(
    active_paths: &[SourceLocator],
    active_edges: &[LocatorImportEdge],
    repeated: &SourceLocator,
    closing_edge: Option<LocatorImportEdge>,
) -> Vec<ImportCycleEdge> {
    let start = active_paths
        .iter()
        .position(|locator| locator == repeated)
        .unwrap_or(0);
    active_edges
        .get(start..)
        .unwrap_or_default()
        .iter()
        .cloned()
        .chain(closing_edge)
        .map(|edge| ImportCycleEdge {
            from: locator_diagnostic_path(&edge.from),
            to: locator_diagnostic_path(&edge.to),
            site: edge.site,
        })
        .collect()
}

/// Replaces every control character (`U+0000`..`U+001F`: newline, tab,
/// carriage return, ...) of a string literal's text with a space.
///
/// Source provenance (C++):
/// - `compiler/tlib/symbol.cpp`, `Symbol::get(const string&)`: every string
///   becomes a symbol there, and its control characters are replaced with
///   white spaces before hashing. A multi-line label, `declare` value or
///   foreign-function string therefore reaches every output (`buildUserInterface`,
///   `metadata()`, JSON, `-uim`) with spaces in place of its newlines.
/// - `compiler/parser/faustparser.y`, `unquote()`/`replaceCR()`: the `uqstring`
///   rule also maps `\n` to a space; it is subsumed by `Symbol::get`.
///
/// Mapping status: `1:1` for string-literal tokens. The source has no escape
/// processing: a backslash followed by `n` is two ordinary characters and is
/// kept. Bytes `>= 0x80` (UTF-8 continuation bytes) are never control
/// characters, so non-ASCII text is unchanged.
fn blank_control_chars(text: &str) -> std::borrow::Cow<'_, str> {
    if text.chars().any(|c| c < ' ') {
        std::borrow::Cow::Owned(
            text.chars()
                .map(|c| if c < ' ' { ' ' } else { c })
                .collect(),
        )
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

fn string_node_text_from_arena(arena: &TreeArena, node: TreeId) -> Option<&str> {
    match arena.kind(node) {
        Some(NodeKind::StringLiteral(value)) => Some(value.as_ref()),
        Some(NodeKind::Symbol(value)) => Some(value.as_ref()),
        _ => None,
    }
}

/// Reconstructs the source-to-destination node mapping for one subtree cloned
/// with `TreeArena::clone_subtree_from`.
///
/// Both trees preserve ordered child structure. Destination hash-consing may
/// map several source ids to one destination id, which is intentional: the
/// occurrence provenance copied through this map retains their distinct
/// source locations.
fn map_cloned_subtree_nodes(
    destination: &TreeArena,
    destination_root: TreeId,
    source: &TreeArena,
    source_root: TreeId,
    mapping: &mut std::collections::HashMap<TreeId, TreeId>,
) {
    let mut stack = vec![(source_root, destination_root)];
    while let Some((source_node, destination_node)) = stack.pop() {
        if mapping.insert(source_node, destination_node).is_some() {
            continue;
        }
        let source_children = source.children(source_node).unwrap_or(&[]);
        let destination_children = destination.children(destination_node).unwrap_or(&[]);
        for (&source_child, &destination_child) in source_children.iter().zip(destination_children)
        {
            stack.push((source_child, destination_child));
        }
    }
}

/// Parses the minimal prototype sentence `process = _;`.
#[must_use]
/// Minimal parser smoke-check used by tests and tooling.
pub fn parse_minimal(input: &str) -> bool {
    let output = parse_program(input, "<memory>");
    output.root.is_some() && output.errors.is_empty()
}

/// Updates parser cursor from one lexed token, then tags `sym` as use-site at that location.
pub fn set_use_prop_from_token(ctx: &mut ParserCtx, sym: TreeId, file: &str, token: &LexedToken) {
    ctx.set_cursor_with_col(file, token.start_line, token.start_col);
    ctx.set_use_prop_at_cursor(sym);
}

/// Converts parser-local diagnostics to the shared workspace diagnostic model.
fn parser_ctx_to_bundle(ctx: &ParserCtx) -> DiagnosticBundle {
    let diagnostics = ctx
        .diagnostics()
        .iter()
        .map(|diag| {
            let mut out = Diagnostic::new(
                diag.severity,
                Stage::Parser,
                diag.code,
                diag.message.clone(),
            );
            if let Some(location) = &diag.location {
                let span = SourceSpan::new(
                    location.file(),
                    location.line(),
                    location.col(),
                    location.end_line(),
                    location.end_col(),
                );
                out = out.with_label(Label::new(
                    LabelStyle::Primary,
                    span,
                    diag.primary_message.clone(),
                ));
            }
            for site in &diag.related_sites {
                let span = SourceSpan::new(
                    site.location.file(),
                    site.location.line(),
                    site.location.col(),
                    site.location.end_line(),
                    site.location.end_col(),
                );
                out = out.with_label(
                    Label::new(LabelStyle::Secondary, span, site.message.clone())
                        .with_role(site.role),
                );
            }
            if let Some(detail_code) = &diag.detail_code {
                out = out.with_detail_code(detail_code.clone());
            }
            for (key, value) in &diag.facts {
                out = out.with_fact(key.clone(), value.clone());
            }
            for note in &diag.notes {
                out = out.with_note(note.clone());
            }
            for help in &diag.help {
                out = out.with_help(help.clone());
            }
            out
        })
        .collect::<Vec<_>>();
    DiagnosticBundle::from(diagnostics)
}

/// Maps lexer/parser engine errors to stable diagnostic codes.
fn parser_code_for_lex_parse_error(
    err: &lrpar::LexParseError<u32, lrlex::DefaultLexerTypes<u32>>,
) -> DiagnosticCode {
    match err {
        lrpar::LexParseError::LexError(_) => codes::LEX_INVALID_TOKEN,
        lrpar::LexParseError::ParseError(_) => codes::PARSE_UNEXPECTED_TOKEN,
    }
}
