//! Several assemblies loaded side by side.
//!
//! One assembly is rarely enough. In a Unity game nearly every class the game
//! defines derives from `UnityEngine.MonoBehaviour`, which lives in
//! `UnityEngine.CoreModule.dll`, and a field of type `Vector3` or `DateTime` is
//! stored inline with a size only its own assembly knows. Until those files are
//! read too, the base chain stops at a name and every offset after it is
//! unknown — 244 of the 260 types a real game's `Assembly-CSharp.dll` could not
//! lay out on its own failed for exactly this reason.
//!
//! An [`AssemblySet`] resolves a name the way the runtime would: a reference
//! says which assembly the type lives in, that assembly is looked up by name,
//! and a **facade** (`netstandard`, which declares nothing and forwards every
//! type elsewhere) is followed to the assembly that actually defines it.
//!
//! Like the rest of `gamegene-core`, nothing here opens a file: [`load`] asks
//! the caller for each assembly's bytes by name, so where they come from (a
//! game's `Managed` folder, or a test's buffer) is not this module's business.

use crate::error::MetaError;
use crate::metadata::sig::SigType;
use crate::metadata::{parse, Assembly, RefScope, TypeDef, TypeLink};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;

/// How many forwarders are followed before giving up. A real chain is one hop
/// (`netstandard` → `mscorlib`); the cap stops two facades that forward to each
/// other from looping.
const MAX_FORWARDS: u32 = 8;

/// One type in an [`AssemblySet`]: which assembly, and which row of it.
///
/// A bare type index is only meaningful inside one assembly; once a base class
/// can live in another file, every reference to a type has to say which file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TypeId {
    /// Index into [`AssemblySet::assemblies`].
    pub assembly: usize,
    /// Index into that assembly's [`Assembly::types`].
    pub index: usize,
}

impl fmt::Display for TypeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.assembly, self.index)
    }
}

/// A name that could not be turned into a type, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unresolved {
    /// The type's full name.
    pub name: String,
    /// The assembly the reference says it lives in, when it says.
    pub assembly: Option<String>,
    /// Whether that assembly is loaded. `false` is the actionable case: the
    /// file is missing, and adding it would answer the question.
    pub loaded: bool,
}

/// A group of parsed assemblies that can name each other's types.
#[derive(Debug, Clone, Default)]
pub struct AssemblySet {
    assemblies: Vec<Assembly>,
    /// Lower-cased simple name → index. Assembly names compare
    /// case-insensitively, the same as the files they come from on Windows.
    by_name: HashMap<String, usize>,
    /// Per assembly: full type name → type index.
    defs: Vec<HashMap<String, usize>>,
    /// Per assembly: full name of each type it references → where it says the
    /// type lives. One assembly never refers to the same name in two places in
    /// practice, so the name is enough of a key.
    scopes: Vec<HashMap<String, RefScope>>,
    /// Per assembly: forwarded full name → where it is forwarded to.
    forwards: Vec<HashMap<String, RefScope>>,
}

impl From<Assembly> for AssemblySet {
    fn from(asm: Assembly) -> Self {
        AssemblySet::new(vec![asm])
    }
}

impl AssemblySet {
    /// Index a list of assemblies. When two share a name, the first wins for
    /// lookups by name; both stay listed.
    pub fn new(assemblies: Vec<Assembly>) -> Self {
        let mut by_name = HashMap::new();
        let mut defs = Vec::with_capacity(assemblies.len());
        let mut scopes = Vec::with_capacity(assemblies.len());
        let mut forwards = Vec::with_capacity(assemblies.len());
        for (i, asm) in assemblies.iter().enumerate() {
            if !asm.name.is_empty() {
                by_name.entry(asm.name.to_ascii_lowercase()).or_insert(i);
            }
            let mut d = HashMap::with_capacity(asm.types.len());
            for t in 0..asm.types.len() {
                // First definition wins: a compiler can emit the same
                // `<PrivateImplementationDetails>` name more than once.
                d.entry(asm.full_name(t)).or_insert(t);
            }
            defs.push(d);
            scopes.push(
                asm.type_refs
                    .iter()
                    .map(|r| (r.name.clone(), r.scope.clone()))
                    .collect(),
            );
            forwards.push(
                asm.exported
                    .iter()
                    .map(|r| (r.name.clone(), r.scope.clone()))
                    .collect(),
            );
        }
        AssemblySet {
            assemblies,
            by_name,
            defs,
            scopes,
            forwards,
        }
    }

    /// Every assembly, in load order.
    pub fn assemblies(&self) -> &[Assembly] {
        &self.assemblies
    }

    /// The assembly at `index`.
    pub fn assembly(&self, index: usize) -> Option<&Assembly> {
        self.assemblies.get(index)
    }

    /// The index of the assembly with this simple name.
    pub fn assembly_index(&self, name: &str) -> Option<usize> {
        self.by_name.get(&name.to_ascii_lowercase()).copied()
    }

    /// The type a [`TypeId`] names.
    pub fn get(&self, id: TypeId) -> Option<&TypeDef> {
        self.assemblies.get(id.assembly)?.types.get(id.index)
    }

    /// `Some.Space.Outer+Inner`, as [`Assembly::full_name`] prints it.
    pub fn full_name(&self, id: TypeId) -> String {
        self.assemblies
            .get(id.assembly)
            .map(|a| a.full_name(id.index))
            .unwrap_or_default()
    }

    /// Whether the type is a struct or enum (stored inline, no header).
    pub fn is_value_type(&self, id: TypeId) -> bool {
        self.assemblies
            .get(id.assembly)
            .is_some_and(|a| a.is_value_type(id.index))
    }

    /// Every type in the set, assembly by assembly.
    pub fn ids(&self) -> impl Iterator<Item = TypeId> + '_ {
        self.assemblies.iter().enumerate().flat_map(|(a, asm)| {
            (0..asm.types.len()).map(move |i| TypeId {
                assembly: a,
                index: i,
            })
        })
    }

    /// The first type whose full name, qualified name or bare name is `name`,
    /// searching assemblies in load order — so a user can type `RPGStats`.
    pub fn find(&self, name: &str) -> Option<TypeId> {
        self.assemblies.iter().enumerate().find_map(|(a, asm)| {
            asm.find_index(name)
                .or_else(|| self.defs[a].get(name).copied())
                .map(|index| TypeId { assembly: a, index })
        })
    }

    /// Name a field type for display, in the context of the assembly that
    /// declared the field (a `TypeLink::Def` index means nothing outside it).
    pub fn describe(&self, assembly: usize, ty: &SigType) -> String {
        self.assemblies
            .get(assembly)
            .map(|a| a.describe(ty))
            .unwrap_or_default()
    }

    /// Follow a [`TypeLink`] that appears in assembly `from` to the type it
    /// names. A [`TypeLink::Spec`] (a constructed generic) names no single
    /// type and is reported as unresolved.
    pub fn resolve(&self, from: usize, link: &TypeLink) -> Result<TypeId, Unresolved> {
        match link {
            TypeLink::Def(index) => {
                let id = TypeId {
                    assembly: from,
                    index: *index,
                };
                match self.get(id) {
                    Some(_) => Ok(id),
                    None => Err(Unresolved {
                        name: format!("#{index}"),
                        assembly: self.assemblies.get(from).map(|a| a.name.clone()),
                        loaded: true,
                    }),
                }
            }
            TypeLink::External(name) => self.resolve_name(from, name),
            TypeLink::Spec => Err(Unresolved {
                name: "<constructed type>".into(),
                assembly: None,
                loaded: true,
            }),
        }
    }

    /// Find the type a reference in assembly `from` means by `name`.
    ///
    /// The reference's own scope decides where to look. With no scope to go
    /// on — a hand-built assembly, or a scope this reader cannot interpret —
    /// it searches `from` and then every other assembly in load order.
    pub fn resolve_name(&self, from: usize, name: &str) -> Result<TypeId, Unresolved> {
        match self.scopes.get(from).and_then(|s| s.get(name)) {
            Some(RefScope::Assembly(asm)) => self.find_in(asm, name, 0),
            Some(RefScope::Local) => self.defs[from]
                .get(name)
                .map(|&index| TypeId {
                    assembly: from,
                    index,
                })
                .ok_or_else(|| Unresolved {
                    name: name.into(),
                    assembly: Some(self.assemblies[from].name.clone()),
                    loaded: true,
                }),
            _ => self.search(from, name),
        }
    }

    /// Look `name` up in the assembly called `asm`, following forwarders.
    fn find_in(&self, asm: &str, name: &str, hops: u32) -> Result<TypeId, Unresolved> {
        let Some(a) = self.assembly_index(asm) else {
            return Err(Unresolved {
                name: name.into(),
                assembly: Some(asm.into()),
                loaded: false,
            });
        };
        if let Some(&index) = self.defs[a].get(name) {
            return Ok(TypeId { assembly: a, index });
        }
        // A facade declares nothing; its ExportedType rows say where each
        // type really is.
        if hops < MAX_FORWARDS {
            if let Some(RefScope::Assembly(next)) = self.forwards[a].get(name) {
                return self.find_in(next, name, hops + 1);
            }
        }
        Err(Unresolved {
            name: name.into(),
            assembly: Some(self.assemblies[a].name.clone()),
            loaded: true,
        })
    }

    /// Unscoped lookup: `from` first, then everything else in load order.
    fn search(&self, from: usize, name: &str) -> Result<TypeId, Unresolved> {
        let order = std::iter::once(from).chain((0..self.assemblies.len()).filter(|&a| a != from));
        for a in order {
            if let Some(&index) = self.defs.get(a).and_then(|d| d.get(name)) {
                return Ok(TypeId { assembly: a, index });
            }
        }
        Err(Unresolved {
            name: name.into(),
            assembly: None,
            loaded: false,
        })
    }
}

/// What happened to the assemblies [`load`] went looking for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoadReport {
    /// Indexes into the set of the assemblies that were asked for directly —
    /// the game's own code, as opposed to what it pulled in.
    pub roots: Vec<usize>,
    /// Assemblies something referenced but `fetch` could not supply. Types
    /// that need one of these stay without a layout, and say which file.
    pub missing: Vec<String>,
    /// Files that were supplied but are not managed assemblies (or are
    /// damaged), with the reason.
    pub failed: Vec<(String, MetaError)>,
}

/// Load `roots` and, transitively, every assembly they reference.
///
/// `fetch(name)` returns the bytes of the assembly with that simple name —
/// typically `<name>.dll` from the game's `Managed` folder — or `None` if
/// there is none. Each file's bytes are dropped once parsed; the set keeps
/// only names and layouts.
pub fn load(
    roots: &[String],
    mut fetch: impl FnMut(&str) -> Option<Vec<u8>>,
) -> (AssemblySet, LoadReport) {
    let mut assemblies = Vec::new();
    let mut report = LoadReport::default();
    let mut seen: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<(String, bool)> = VecDeque::new();
    for r in roots {
        if seen.insert(r.to_ascii_lowercase()) {
            queue.push_back((r.clone(), true));
        }
    }

    while let Some((name, is_root)) = queue.pop_front() {
        let Some(bytes) = fetch(&name) else {
            report.missing.push(name);
            continue;
        };
        match parse(&bytes) {
            Ok(asm) => {
                for r in &asm.references {
                    if seen.insert(r.to_ascii_lowercase()) {
                        queue.push_back((r.clone(), false));
                    }
                }
                if is_root {
                    report.roots.push(assemblies.len());
                }
                assemblies.push(asm);
            }
            Err(e) => report.failed.push((name, e)),
        }
    }
    (AssemblySet::new(assemblies), report)
}

/// Whether an assembly is part of the engine or the .NET runtime rather than
/// the game itself, judged by its name.
///
/// Used to pick which assemblies in a `Managed` folder to start from: the
/// game's own code (`Assembly-CSharp`, any asmdef assembly, a plugin) is a
/// root, and the framework is loaded only as far as the game references it.
/// A wrong answer is cheap either way — a framework assembly taken for a root
/// adds types to the list, and one taken for framework is still loaded the
/// moment the game references it.
pub fn is_framework_assembly(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == "mscorlib"
        || n == "netstandard"
        || n == "system"
        || n.starts_with("system.")
        || n.starts_with("mono.")
        || n.starts_with("microsoft.")
        || n == "unityengine"
        || n.starts_with("unityengine.")
        || n.starts_with("unity.")
        || n.starts_with("nunit.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata::{FieldDef, TypeRef};

    fn class(ns: &str, name: &str, extends: Option<TypeLink>) -> TypeDef {
        TypeDef {
            namespace: ns.into(),
            name: name.into(),
            flags: 0x0010_0001,
            extends,
            enclosing: None,
            generic_params: 0,
            packing: 0,
            class_size: 0,
            fields: Vec::<FieldDef>::new(),
        }
    }

    fn reference(name: &str, asm: &str) -> TypeRef {
        TypeRef {
            name: name.into(),
            scope: RefScope::Assembly(asm.into()),
        }
    }

    fn assembly(name: &str, types: Vec<TypeDef>, refs: Vec<TypeRef>) -> Assembly {
        Assembly {
            name: name.into(),
            references: Vec::new(),
            types,
            type_refs: refs,
            exported: Vec::new(),
        }
    }

    #[test]
    fn a_scoped_reference_is_found_in_the_assembly_it_names() {
        // Both files define `Shared.Thing`; the reference says which one.
        let game = assembly("Game", vec![], vec![reference("Shared.Thing", "B")]);
        let a = assembly("A", vec![class("Shared", "Thing", None)], vec![]);
        let b = assembly("B", vec![class("Shared", "Thing", None)], vec![]);
        let set = AssemblySet::new(vec![game, a, b]);
        assert_eq!(
            set.resolve_name(0, "Shared.Thing"),
            Ok(TypeId {
                assembly: 2,
                index: 0
            })
        );
    }

    #[test]
    fn a_missing_assembly_is_named_so_the_user_knows_which_file_to_add() {
        let game = assembly(
            "Game",
            vec![],
            vec![reference(
                "UnityEngine.MonoBehaviour",
                "UnityEngine.CoreModule",
            )],
        );
        let set = AssemblySet::from(game);
        assert_eq!(
            set.resolve_name(0, "UnityEngine.MonoBehaviour"),
            Err(Unresolved {
                name: "UnityEngine.MonoBehaviour".into(),
                assembly: Some("UnityEngine.CoreModule".into()),
                loaded: false,
            })
        );
    }

    #[test]
    fn a_facade_forwards_to_the_assembly_that_defines_the_type() {
        let game = assembly(
            "Game",
            vec![],
            vec![reference("System.DateTime", "netstandard")],
        );
        let mut facade = assembly("netstandard", vec![], vec![]);
        facade.exported = vec![reference("System.DateTime", "mscorlib")];
        let corlib = assembly("mscorlib", vec![class("System", "DateTime", None)], vec![]);
        let set = AssemblySet::new(vec![game, facade, corlib]);
        assert_eq!(
            set.resolve_name(0, "System.DateTime"),
            Ok(TypeId {
                assembly: 2,
                index: 0
            })
        );
    }

    #[test]
    fn forwarders_that_point_at_each_other_stop_instead_of_looping() {
        let game = assembly("Game", vec![], vec![reference("X.Y", "A")]);
        let mut a = assembly("A", vec![], vec![]);
        a.exported = vec![reference("X.Y", "B")];
        let mut b = assembly("B", vec![], vec![]);
        b.exported = vec![reference("X.Y", "A")];
        let set = AssemblySet::new(vec![game, a, b]);
        assert!(set.resolve_name(0, "X.Y").is_err());
    }

    /// Naming a type walked out through the types around it without a limit, so
    /// two that claim to be inside each other overflowed the stack.
    #[test]
    fn types_nested_in_each_other_or_without_end_still_get_a_name() {
        let nested = |i: usize, enclosing| TypeDef {
            enclosing,
            ..class("", &format!("T{i}"), None)
        };
        let pair = vec![nested(0, Some(1)), nested(1, Some(0)), nested(2, Some(2))];
        let set = AssemblySet::from(assembly("Game", pair, vec![]));
        for index in 0..3 {
            let name = set.full_name(TypeId { assembly: 0, index });
            assert!(name.ends_with(&format!("+T{index}")), "{name}");
        }

        let chain = (0..200_000).map(|i| nested(i, i.checked_sub(1))).collect();
        let set = AssemblySet::from(assembly("Game", chain, vec![]));
        let name = |index| set.full_name(TypeId { assembly: 0, index });
        assert_eq!(name(2), "T0+T1+T2");
        assert!(name(199_999).ends_with("+T199998+T199999"));
    }

    #[test]
    fn assembly_names_match_without_regard_to_case() {
        let game = assembly("Game", vec![], vec![reference("System.Object", "MSCORLIB")]);
        let corlib = assembly("mscorlib", vec![class("System", "Object", None)], vec![]);
        let set = AssemblySet::new(vec![game, corlib]);
        assert!(set.resolve_name(0, "System.Object").is_ok());
    }

    #[test]
    fn an_unscoped_name_searches_its_own_assembly_first() {
        let a = assembly("A", vec![class("N", "T", None)], vec![]);
        let b = assembly("B", vec![class("N", "T", None)], vec![]);
        let set = AssemblySet::new(vec![a, b]);
        assert_eq!(set.resolve_name(1, "N.T").unwrap().assembly, 1);
        assert_eq!(set.resolve_name(0, "N.T").unwrap().assembly, 0);
    }

    #[test]
    fn load_follows_references_and_reports_what_it_could_not_find() {
        // Built from parsed images in the integration tests; here the closure
        // contract alone: a root that cannot be fetched is reported, not fatal.
        let (set, report) = load(&["Nope".to_string()], |_| None);
        assert!(set.assemblies().is_empty());
        assert_eq!(report.missing, ["Nope"]);
        assert!(report.roots.is_empty());

        let (_, report) = load(&["Junk".to_string()], |_| Some(b"not a pe".to_vec()));
        assert_eq!(report.failed, [("Junk".to_string(), MetaError::NotPe)]);
    }

    #[test]
    fn framework_assemblies_are_told_from_game_code_by_name() {
        for f in [
            "mscorlib",
            "netstandard",
            "System",
            "System.Core",
            "Mono.Security",
            "UnityEngine",
            "UnityEngine.CoreModule",
            "Unity.TextMeshPro",
        ] {
            assert!(is_framework_assembly(f), "{f}");
        }
        for g in [
            "Assembly-CSharp",
            "Assembly-CSharp-firstpass",
            "Game.Runtime",
            "DOTween",
        ] {
            assert!(!is_framework_assembly(g), "{g}");
        }
    }
}
