//! The type browser: a Mono/Unity game's real class and field names, with
//! their offsets, read off disk.
//!
//! The engine is `gamegene_core::metadata` (tested against synthetic
//! assemblies). This panel finds the game's `Managed` folder, reads its
//! assemblies on a worker thread, lists the game's types, and lays one out —
//! and, given an address, reads each field's live value through the attached
//! process. Reading files is the only thing it adds: no new OS API, nothing
//! injected (ROADMAP "static metadata, not injection").

use super::*;

use gamegene_core::metadata::layout::{self as meta_layout, LayoutOptions};
use gamegene_core::metadata::set::{is_framework_assembly, load};
use gamegene_core::{AssemblySet, LayoutError, LoadReport, ModuleInfo, SigType, TypeId};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;

/// One loaded `Managed` folder.
pub(super) struct Loaded {
    pub dir: PathBuf,
    pub set: AssemblySet,
    pub report: LoadReport,
    /// How many types the game itself has. Counted once: naming and sorting
    /// ten thousand types took over 2 ms of every frame.
    game_types: usize,
}

impl Loaded {
    fn new(dir: PathBuf, set: AssemblySet, report: LoadReport) -> Self {
        let game_types = list_types(&set, &report.roots, false, "").len();
        Loaded {
            dir,
            set,
            report,
            game_types,
        }
    }
}

/// State for the type browser window.
#[derive(Default)]
pub(super) struct TypesPanel {
    pub show: bool,
    /// The `Managed` folder, as typed or detected.
    pub dir_input: String,
    /// The folder being read on a worker thread, if any.
    job: Option<JoinHandle<Loaded>>,
    pub loaded: Option<Loaded>,
    pub error: Option<String>,
    pub query: String,
    /// List the engine's and the runtime's types too, not just the game's.
    pub show_all: bool,
    /// Mono's GC-aware field order. See `LayoutOptions::reference_first`.
    pub reference_first: bool,
    pub selected: Option<TypeId>,
    /// The filtered list, rebuilt only when what it depends on changes — a
    /// game can have tens of thousands of types once the engine is loaded.
    listed: Vec<TypeId>,
    listed_for: Option<(String, bool, usize)>,
    /// Bumped on every load, so the list cache knows its set is stale.
    generation: usize,
    /// The address typed in (hex), and which field it points at: 0 is the
    /// start of the instance, `n` is the `n`-th field of the layout.
    pub addr_input: String,
    pub anchor: usize,
    /// The anchor was just picked: bring its row into view.
    show_anchor: bool,
}

/// Where a Unity game's `Managed` folder would be. Candidates only; the caller
/// checks which one exists.
pub(super) fn managed_dir_candidates(modules: &[ModuleInfo]) -> Vec<PathBuf> {
    prefs::unity_data_dirs(modules)
        .into_iter()
        .map(|dir| dir.join("Managed"))
        .collect()
}

/// Read a `Managed` folder: every non-framework assembly is a root, and what
/// they reference is pulled in from the same folder. File names are matched
/// without regard to case, the way Windows (and the game) would find them.
pub(super) fn load_managed(dir: &Path) -> Loaded {
    let mut files: HashMap<String, PathBuf> = HashMap::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let path = e.path();
            let is_dll = path
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| x.eq_ignore_ascii_case("dll"));
            if let (true, Some(stem)) = (is_dll, path.file_stem().and_then(|s| s.to_str())) {
                files.insert(stem.to_ascii_lowercase(), path.clone());
            }
        }
    }
    let mut roots: Vec<String> = files
        .values()
        .filter_map(|p| p.file_stem()?.to_str().map(str::to_owned))
        .filter(|n| !is_framework_assembly(n))
        .collect();
    // `Assembly-CSharp` first, then by name, so the list opens on the game's
    // main code and the order is stable between loads.
    roots.sort_by_key(|n| (!n.starts_with("Assembly-CSharp"), n.to_ascii_lowercase()));

    let (set, report) = load(&roots, |name| {
        files
            .get(&name.to_ascii_lowercase())
            .and_then(|p| std::fs::read(p).ok())
    });
    Loaded::new(dir.to_path_buf(), set, report)
}

/// The types the list shows: the game's own (or everything), minus what has
/// no layout to browse — interfaces and compiler-generated `<…>` types —
/// filtered by a case-insensitive substring, sorted by name.
pub(super) fn list_types(
    set: &AssemblySet,
    roots: &[usize],
    show_all: bool,
    query: &str,
) -> Vec<TypeId> {
    let q = query.trim().to_lowercase();
    let mut out: Vec<(String, TypeId)> = set
        .ids()
        .filter(|id| show_all || roots.contains(&id.assembly))
        .filter_map(|id| {
            let t = set.get(id)?;
            if t.is_interface() || t.name.starts_with('<') || t.name.is_empty() {
                return None;
            }
            let name = set.full_name(id);
            if !q.is_empty() && !name.to_lowercase().contains(&q) {
                return None;
            }
            Some((name, id))
        })
        .collect();
    out.sort_by_cached_key(|a| a.0.to_lowercase());
    out.into_iter().map(|(_, id)| id).collect()
}

/// The scalar type a field can be read and edited as, if it has one.
/// An enum reads as its underlying integer; references and inline structs
/// have no single scalar value.
pub(super) fn scalar_of(set: &AssemblySet, from: usize, ty: &SigType) -> Option<ValueType> {
    Some(match ty {
        SigType::Bool | SigType::U1 => ValueType::U8,
        SigType::I1 => ValueType::I8,
        SigType::I2 => ValueType::I16,
        SigType::U2 | SigType::Char => ValueType::U16,
        SigType::I4 => ValueType::I32,
        SigType::U4 => ValueType::U32,
        SigType::I8 => ValueType::I64,
        SigType::U8 => ValueType::U64,
        SigType::R4 => ValueType::F32,
        SigType::R8 => ValueType::F64,
        SigType::ValueType(link) => {
            let id = set.resolve(from, link).ok()?;
            let asm = set.assembly(id.assembly)?;
            if !asm.is_enum(id.index) {
                return None;
            }
            let value = asm.types[id.index].instance_fields().next()?;
            return scalar_of(set, id.assembly, value.ty.as_ref()?);
        }
        _ => return None,
    })
}

/// Whether a field holds a pointer (shown as an address rather than a number).
fn is_pointer(ty: &SigType) -> bool {
    matches!(
        ty,
        SigType::Str
            | SigType::Object
            | SigType::Class(_)
            | SigType::SzArray(_)
            | SigType::Array { .. }
            | SigType::Ptr(_)
            | SigType::FnPtr
            | SigType::IntPtr
            | SigType::UIntPtr
            | SigType::GenericInst {
                value_type: false,
                ..
            }
    )
}

/// What to show in a field's value column: the number for a scalar, the
/// address for a reference, nothing for an inline struct (it has no single
/// value) or an unreadable address.
pub(super) fn field_value(
    src: &dyn MemorySource,
    addr: u64,
    scalar: Option<ValueType>,
    ty: &SigType,
) -> Option<String> {
    match scalar {
        Some(vt) => read_value(src, addr, vt).map(|v| v.display()),
        None if is_pointer(ty) => match read_value(src, addr, ValueType::U64)? {
            ScanValue::U64(p) => Some(format!("{p:#X}")),
            other => Some(other.display()),
        },
        None => None,
    }
}

/// The refusal, in the user's language where it is one they can act on.
fn refusal_text(tr: &i18n::Tr, e: &LayoutError) -> String {
    match e {
        LayoutError::MissingAssembly { assembly, .. } => {
            format!("{} {assembly}.dll", tr.types_needs)
        }
        LayoutError::Generic(_) => tr.types_generic.to_string(),
        LayoutError::Interface(_) => tr.types_interface.to_string(),
        other => other.to_string(),
    }
}

impl GameGeneApp {
    /// Start reading the folder in the input box on a worker thread.
    pub(super) fn types_load(&mut self) {
        let tr = self.tr();
        let dir = PathBuf::from(self.types.dir_input.trim());
        if !dir.is_dir() {
            self.types.error = Some(tr.types_bad_dir.to_string());
            return;
        }
        self.types.error = None;
        self.types.job = Some(std::thread::spawn(move || load_managed(&dir)));
    }

    /// Find the attached game's `Managed` folder next to its executable, and
    /// load it.
    pub(super) fn types_detect(&mut self) {
        let tr = self.tr();
        let Some(src) = self.source.as_deref() else {
            self.types.error = Some(tr.not_attached.to_string());
            return;
        };
        match managed_dir_candidates(&src.modules())
            .into_iter()
            .find(|d| d.is_dir())
        {
            Some(dir) => {
                self.types.dir_input = dir.display().to_string();
                self.types_load();
            }
            None => self.types.error = Some(tr.types_no_dir.to_string()),
        }
    }

    /// Collect a finished load. Returns whether one is still running.
    fn types_pump(&mut self) -> bool {
        let done = self.types.job.as_ref().is_some_and(|j| j.is_finished());
        if done {
            if let Some(job) = self.types.job.take() {
                match job.join() {
                    Ok(loaded) => {
                        self.types.loaded = Some(loaded);
                        self.types.selected = None;
                        self.types.anchor = 0;
                        self.types.generation += 1;
                    }
                    Err(_) => self.types.error = Some(self.tr().types_bad_dir.to_string()),
                }
            }
        }
        self.types.job.is_some()
    }

    pub(super) fn types_window(&mut self, ctx: &egui::Context) {
        if !self.types.show {
            return;
        }
        let loading = self.types_pump();
        if loading {
            ctx.request_repaint();
        }

        let tr = self.tr();
        let mut open = true;
        let mut detect = false;
        let mut browse = false;
        let mut start_load = false;
        let mut add: Option<(u64, ValueType, String)> = None;
        let mut open_mem: Option<u64> = None;

        // Refresh the list cache when the query, the scope or the set changed.
        let key = (
            self.types.query.clone(),
            self.types.show_all,
            self.types.generation,
        );
        if self.types.listed_for.as_ref() != Some(&key) {
            self.types.listed = match &self.types.loaded {
                Some(l) => list_types(
                    &l.set,
                    &l.report.roots,
                    self.types.show_all,
                    &self.types.query,
                ),
                None => Vec::new(),
            };
            self.types.listed_for = Some(key);
        }

        // Clamp to the screen every frame: a persisted size from an older
        // version must not spill past the window (see the layout probe).
        let max_size = ctx.screen_rect().shrink(24.0).size() - egui::vec2(16.0, 56.0);
        egui::Window::new(tr.types_title)
            .open(&mut open)
            .resizable(true)
            .default_width(760.0)
            .default_height(520.0)
            .min_width(420.0)
            .min_height(300.0)
            .max_width(max_size.x)
            .max_height(max_size.y)
            .show(ctx, |ui| {
                ui.label(egui::RichText::new(tr.types_purpose).weak());
                ui.add_space(4.0);

                ui.add_enabled_ui(!loading, |ui| {
                    ui.horizontal(|ui| {
                        bar_label(ui, tr.types_folder);
                        let resp = ui.add(control_edit(&mut self.types.dir_input, 340.0));
                        if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            start_load = true;
                        }
                        if ui.button(tr.types_detect).clicked() {
                            detect = true;
                        }
                        if ui.button(tr.types_browse).clicked() {
                            browse = true;
                        }
                        if ui.button(tr.types_load).clicked() {
                            start_load = true;
                        }
                    });
                });

                if loading {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(tr.types_loading);
                    });
                }
                if let Some(err) = &self.types.error {
                    ui.colored_label(ui.visuals().error_fg_color, err);
                }

                let Some(loaded) = &self.types.loaded else {
                    if !loading {
                        ui.add_space(8.0);
                        ui.label(egui::RichText::new(tr.types_none_loaded).weak());
                    }
                    return;
                };
                let set = &loaded.set;

                ui.label(format!(
                    "{}  ·  {} {}  ·  {} {}",
                    loaded.dir.display(),
                    set.assemblies().len(),
                    tr.types_assemblies,
                    loaded.game_types,
                    tr.types_game_types
                ));
                // Said either way: with nothing here, "none missing" and "not
                // checked" looked the same.
                let missing = &loaded.report.missing;
                if missing.is_empty() {
                    ui.label(egui::RichText::new(format!("{} 0", tr.types_missing)).weak());
                } else {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        format!("{} {}", tr.types_missing, missing.join(", ")),
                    );
                }
                if !loaded.report.failed.is_empty() {
                    let names: Vec<_> = loaded
                        .report
                        .failed
                        .iter()
                        .map(|(n, _)| n.as_str())
                        .collect();
                    ui.label(
                        egui::RichText::new(format!("{} {}", tr.types_failed, names.join(", ")))
                            .weak(),
                    );
                }

                ui.horizontal(|ui| {
                    bar_label(ui, tr.types_search);
                    ui.add(control_edit(&mut self.types.query, 200.0));
                    ui.checkbox(&mut self.types.show_all, tr.types_framework);
                    ui.checkbox(&mut self.types.reference_first, tr.types_gc_order)
                        .on_hover_text(tr.types_gc_hint);
                });
                ui.separator();

                let height = ui.available_height();
                ui.horizontal_top(|ui| {
                    // --- The type list ---------------------------------------
                    ui.allocate_ui_with_layout(
                        egui::vec2(260.0, height),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            let row_h = ui.spacing().interact_size.y;
                            egui::ScrollArea::vertical()
                                .id_source("types-list")
                                .auto_shrink([false, false])
                                .show_rows(ui, row_h, self.types.listed.len(), |ui, range| {
                                    for &id in &self.types.listed[range] {
                                        let name = set.full_name(id);
                                        let picked = self.types.selected == Some(id);
                                        if ui.selectable_label(picked, name).clicked() && !picked {
                                            self.types.selected = Some(id);
                                            self.types.anchor = 0;
                                        }
                                    }
                                });
                        },
                    );
                    ui.separator();

                    // --- The selected type's layout --------------------------
                    ui.vertical(|ui| {
                        let Some(id) = self.types.selected else {
                            ui.label(egui::RichText::new(tr.types_pick).weak());
                            return;
                        };
                        let asm_name = set
                            .assembly(id.assembly)
                            .map(|a| a.name.clone())
                            .unwrap_or_default();
                        ui.heading(set.full_name(id));
                        let options = LayoutOptions {
                            reference_first: self.types.reference_first,
                        };
                        let layout = match meta_layout::of_with(set, id, options) {
                            Ok(l) => l,
                            Err(e) => {
                                ui.label(egui::RichText::new(&asm_name).weak());
                                ui.colored_label(
                                    ui.visuals().error_fg_color,
                                    format!("{} {}", tr.types_no_layout, refusal_text(tr, &e)),
                                );
                                return;
                            }
                        };
                        let kind = if set.is_value_type(id) {
                            format!("  ·  {}", tr.types_value_type)
                        } else {
                            String::new()
                        };
                        ui.label(
                            egui::RichText::new(format!(
                                "{asm_name}{kind}  ·  {} {:#X}  ·  {} {:#X}",
                                tr.types_size, layout.size, tr.types_own_from, layout.base_size
                            ))
                            .weak(),
                        );

                        // Address + which field it is the address of.
                        ui.horizontal(|ui| {
                            bar_label(ui, tr.types_addr);
                            ui.add(
                                control_edit(&mut self.types.addr_input, 150.0)
                                    .font(egui::TextStyle::Monospace),
                            );
                            bar_label(ui, tr.types_addr_is);
                            let anchor_label = |i: usize| match i {
                                0 => tr.types_instance_start.to_string(),
                                n => layout
                                    .fields
                                    .get(n - 1)
                                    .map(|f| format!("{} (+{:#X})", f.name, f.offset))
                                    .unwrap_or_default(),
                            };
                            if self.types.anchor > layout.fields.len() {
                                self.types.anchor = 0;
                            }
                            egui::ComboBox::from_id_source("types-anchor")
                                .selected_text(anchor_label(self.types.anchor))
                                .show_ui(ui, |ui| {
                                    for i in 0..=layout.fields.len() {
                                        let picked = ui.selectable_value(
                                            &mut self.types.anchor,
                                            i,
                                            anchor_label(i),
                                        );
                                        self.types.show_anchor |= picked.clicked();
                                    }
                                });
                        });

                        // The instance's start, from the address and anchor.
                        let typed = u64::from_str_radix(
                            self.types.addr_input.trim().trim_start_matches("0x"),
                            16,
                        )
                        .ok();
                        let anchor_offset = match self.types.anchor {
                            0 => 0,
                            n => layout.fields.get(n - 1).map_or(0, |f| f.offset),
                        };
                        let base = typed.and_then(|a| a.checked_sub(anchor_offset));
                        if let Some(b) = base {
                            ui.horizontal(|ui| {
                                ui.monospace(format!("{b:#014X}"));
                                if ui.small_button(tr.mem_view).clicked() {
                                    open_mem = Some(b);
                                }
                            });
                        }

                        let src = self.source.as_deref();
                        let anchor = self.types.anchor;
                        let show_anchor = std::mem::take(&mut self.types.show_anchor);
                        egui::ScrollArea::vertical()
                            .id_source("types-fields")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                egui::Grid::new("types-grid")
                                    .num_columns(5)
                                    // Row 0 is the header, so a field's row is
                                    // its anchor number.
                                    .with_row_color(move |row, style| {
                                        let v = &style.visuals;
                                        if row > 0 && row == anchor {
                                            Some(v.selection.bg_fill.gamma_multiply(0.4))
                                        } else {
                                            (row % 2 == 1).then_some(v.faint_bg_color)
                                        }
                                    })
                                    .show(ui, |ui| {
                                        ui.strong(tr.types_col_offset);
                                        ui.strong(tr.types_col_field);
                                        ui.strong(tr.types_col_type);
                                        ui.strong(tr.types_col_value);
                                        ui.label("");
                                        ui.end_row();
                                        for (i, f) in layout.fields.iter().enumerate() {
                                            let from = f.declared_by.assembly;
                                            let offset =
                                                ui.monospace(format!("+{:#06X}", f.offset));
                                            if show_anchor && i + 1 == anchor {
                                                offset.scroll_to_me(Some(egui::Align::Center));
                                            }
                                            let name = ui.label(&f.name);
                                            if f.inherited {
                                                name.on_hover_text(format!(
                                                    "{} {}",
                                                    tr.types_inherited,
                                                    set.full_name(f.declared_by)
                                                ));
                                            }
                                            ui.label(short_value(&set.describe(from, &f.ty), 28));

                                            let addr = base.map(|b| b + f.offset);
                                            let scalar = scalar_of(set, from, &f.ty);
                                            let value = match (addr, src) {
                                                (Some(a), Some(s)) => {
                                                    field_value(s, a, scalar, &f.ty)
                                                }
                                                _ => None,
                                            };
                                            ui.monospace(short_value(
                                                value.as_deref().unwrap_or("—"),
                                                22,
                                            ));
                                            match (addr, scalar) {
                                                (Some(a), Some(vt)) => {
                                                    if ui
                                                        .small_button("＋")
                                                        .on_hover_text(tr.types_add_hint)
                                                        .clicked()
                                                    {
                                                        let owner = set
                                                            .get(id)
                                                            .map(|t| t.name.clone())
                                                            .unwrap_or_default();
                                                        add = Some((
                                                            a,
                                                            vt,
                                                            format!("{owner}.{}", f.name),
                                                        ));
                                                    }
                                                }
                                                _ => {
                                                    ui.label("");
                                                }
                                            }
                                            ui.end_row();
                                        }
                                    });
                            });
                    });
                });
            });

        if browse {
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                self.types.dir_input = dir.display().to_string();
                start_load = true;
            }
        }
        if detect {
            self.types_detect();
        } else if start_load {
            self.types_load();
        }
        if let Some((addr, ty, label)) = add {
            // Through the same confirmation as an array cell, so the entry can
            // be renamed before it lands in the table.
            self.cheats.pending_add = Some((addr, ty));
            self.cheats.pending_label = label;
        }
        if let Some(b) = open_mem {
            self.open_hex_at(b);
        }
        if !open {
            self.types.show = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gamegene_core::{Assembly, FieldDef, TypeDef, TypeLink};

    fn module(path: &str) -> ModuleInfo {
        ModuleInfo {
            name: Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            base: 0,
            size: 0,
            path: path.into(),
        }
    }

    #[test]
    fn the_managed_folder_is_looked_for_beside_each_executable() {
        let mods = [
            module("/games/Hero/Hero.exe"),
            module("/games/Hero/UnityPlayer.dll"),
            module("/games/Hero/Other.EXE"),
        ];
        assert_eq!(
            managed_dir_candidates(&mods),
            [
                PathBuf::from("/games/Hero/Hero_Data/Managed"),
                PathBuf::from("/games/Hero/Other_Data/Managed"),
            ]
        );
        assert!(managed_dir_candidates(&[module("")]).is_empty());
    }

    fn ty(ns: &str, name: &str, flags: u32, extends: Option<TypeLink>) -> TypeDef {
        TypeDef {
            namespace: ns.into(),
            name: name.into(),
            flags,
            extends,
            enclosing: None,
            generic_params: 0,
            packing: 0,
            class_size: 0,
            fields: Vec::new(),
        }
    }

    fn assembly(name: &str, types: Vec<TypeDef>) -> Assembly {
        Assembly {
            name: name.into(),
            types,
            ..Assembly::default()
        }
    }

    #[test]
    fn the_list_shows_game_types_and_hides_what_has_no_layout() {
        let object = Some(TypeLink::External("System.Object".into()));
        let game = assembly(
            "Assembly-CSharp",
            vec![
                ty("", "Player", 0x0010_0001, object.clone()),
                ty(
                    "",
                    "<PrivateImplementationDetails>",
                    0x0010_0001,
                    object.clone(),
                ),
                ty("", "IThing", 0x0000_00A1, None),
                ty("Game", "Bag", 0x0010_0001, object.clone()),
            ],
        );
        let engine = assembly(
            "UnityEngine.CoreModule",
            vec![ty("UnityEngine", "MonoBehaviour", 0x0010_0001, object)],
        );
        let set = AssemblySet::new(vec![game, engine]);
        let names = |ids: Vec<TypeId>| -> Vec<String> {
            ids.into_iter().map(|id| set.full_name(id)).collect()
        };
        assert_eq!(
            names(list_types(&set, &[0], false, "")),
            ["Game.Bag", "Player"]
        );
        assert_eq!(names(list_types(&set, &[0], false, "PLAY")), ["Player"]);
        assert_eq!(
            names(list_types(&set, &[0], true, "")),
            ["Game.Bag", "Player", "UnityEngine.MonoBehaviour"]
        );
    }

    #[test]
    fn an_enum_field_reads_as_its_underlying_integer() {
        let mut rarity = ty(
            "",
            "Rarity",
            0x0000_0101,
            Some(TypeLink::External("System.Enum".into())),
        );
        rarity.fields = vec![FieldDef {
            name: "value__".into(),
            flags: 0x0606,
            ty: Some(SigType::U1),
            signature: Vec::new(),
            explicit_offset: None,
        }];
        let set = AssemblySet::from(assembly("Game", vec![rarity]));
        assert_eq!(
            scalar_of(&set, 0, &SigType::ValueType(TypeLink::Def(0))),
            Some(ValueType::U8)
        );
        assert_eq!(scalar_of(&set, 0, &SigType::R4), Some(ValueType::F32));
        assert_eq!(
            scalar_of(&set, 0, &SigType::Str),
            None,
            "a reference has no scalar value"
        );
    }

    #[test]
    fn a_field_shows_a_number_a_pointer_or_nothing() {
        use gamegene_core::mock::MockMemory;
        let mem = MockMemory::new(0x1000, 64);
        mem.poke(0x1010, &1234i32.to_le_bytes());
        mem.poke(0x1018, &0x7FF6_1234_5678u64.to_le_bytes());
        assert_eq!(
            field_value(&mem, 0x1010, Some(ValueType::I32), &SigType::I4).as_deref(),
            Some("1234")
        );
        assert_eq!(
            field_value(&mem, 0x1018, None, &SigType::Str).as_deref(),
            Some("0x7FF612345678"),
            "a reference reads as the address it holds"
        );
        assert_eq!(
            field_value(
                &mem,
                0x1010,
                None,
                &SigType::ValueType(TypeLink::External("UnityEngine.Vector3".into()))
            ),
            None,
            "an inline struct has no single value"
        );
        assert_eq!(
            field_value(&mem, 0x9000, Some(ValueType::I32), &SigType::I4),
            None,
            "an unmapped address reads as nothing, not as zero"
        );
    }

    /// Drive the real window: load a folder on the worker, see it arrive,
    /// pick a type and point it at an address — all without a display.
    #[test]
    fn the_window_loads_a_folder_and_lays_out_the_picked_type() {
        use gamegene_core::mock::MockMemory;
        let ctx = egui::Context::default();
        let mut app = GameGeneApp::with_context(&ctx);
        app.source = Some(Arc::new(MockMemory::new(0x1000, 64)));
        app.types.show = true;

        // Nothing loaded: paints the hint, no panic.
        let _ = ctx.run(Default::default(), |ctx| app.types_window(ctx));

        // A folder that does not exist is refused where it can be shown.
        app.types.dir_input = "/definitely/not/here".into();
        app.types_load();
        assert!(app.types.error.is_some());

        // An empty folder loads (as nothing) through the worker thread.
        let dir = std::env::temp_dir().join(format!("gamegene-types-ui-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        app.types.dir_input = dir.display().to_string();
        app.types_load();
        assert!(app.types.error.is_none());
        for _ in 0..200 {
            let _ = ctx.run(Default::default(), |ctx| app.types_window(ctx));
            if app.types.loaded.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(
            app.types.loaded.is_some(),
            "the worker's result is collected"
        );
        std::fs::remove_dir_all(&dir).unwrap();

        // Swap in a set with one class, pick it, aim at its second field.
        let mut player = ty(
            "",
            "Player",
            0x0010_0001,
            Some(TypeLink::External("System.Object".into())),
        );
        let field = |name: &str, ty: SigType| FieldDef {
            name: name.into(),
            flags: 0x0006,
            ty: Some(ty),
            signature: Vec::new(),
            explicit_offset: None,
        };
        player.fields = vec![field("gold", SigType::I4), field("hp", SigType::R4)];
        app.types.loaded = Some(Loaded::new(
            dir.clone(),
            AssemblySet::from(assembly("Assembly-CSharp", vec![player])),
            LoadReport {
                roots: vec![0],
                ..LoadReport::default()
            },
        ));
        app.types.generation += 1;
        let _ = ctx.run(Default::default(), |ctx| app.types_window(ctx));
        assert_eq!(
            app.types.listed.len(),
            1,
            "the list is rebuilt for the new set"
        );

        app.types.selected = Some(app.types.listed[0]);
        app.types.addr_input = "1014".into();
        app.types.anchor = 2; // `hp` at +0x14, so the instance starts at 0x1000
        for _ in 0..2 {
            let _ = ctx.run(Default::default(), |ctx| app.types_window(ctx));
        }
        assert_eq!(app.types.anchor, 2, "a valid anchor survives the frame");

        // An anchor past the end of a smaller layout falls back to the start.
        app.types.anchor = 9;
        let _ = ctx.run(Default::default(), |ctx| app.types_window(ctx));
        assert_eq!(app.types.anchor, 0);
    }

    /// Reported from a real session: a class has more fields than fit, and after
    /// saying which one the address is of there was no telling where it is.
    #[test]
    fn the_field_an_address_is_of_is_scrolled_to_and_marked() {
        use egui::epaint::Shape;
        let ctx = egui::Context::default();
        let mut app = GameGeneApp::with_context(&ctx);
        app.types.show = true;
        let object = Some(TypeLink::External("System.Object".into()));
        let mut enemy = ty("", "Enemy", 0x0010_0001, object);
        enemy.fields = (0..80)
            .map(|i| FieldDef {
                name: format!("field{i}"),
                flags: 0x0006,
                ty: Some(SigType::I4),
                signature: Vec::new(),
                explicit_offset: None,
            })
            .collect();
        app.types.loaded = Some(Loaded::new(
            PathBuf::new(),
            AssemblySet::from(assembly("Assembly-CSharp", vec![enemy])),
            LoadReport {
                roots: vec![0],
                ..LoadReport::default()
            },
        ));
        app.types.selected = Some(TypeId {
            assembly: 0,
            index: 0,
        });
        app.types.anchor = 1;

        // Where the 70th field is on screen, and whether its row is tinted.
        let look = |app: &mut GameGeneApp| {
            let mut seen = (false, false);
            for _ in 0..30 {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1000.0, 700.0),
                    )),
                    ..Default::default()
                };
                let frame = ctx.run(input, |ctx| app.types_window(ctx));
                let tint = ctx.style().visuals.selection.bg_fill.gamma_multiply(0.4);
                let mut at = None;
                let mut tinted = Vec::new();
                for s in &frame.shapes {
                    match &s.shape {
                        Shape::Text(t) if t.galley.text() == "field70" => {
                            let rect = t.galley.rect.translate(t.pos.to_vec2());
                            at = s.clip_rect.contains_rect(rect).then_some(rect);
                        }
                        Shape::Rect(r) if r.fill == tint => tinted.push(r.rect),
                        _ => {}
                    }
                }
                let marked = |r: egui::Rect| tinted.iter().any(|t| t.contains(r.center()));
                seen = (at.is_some(), at.is_some_and(marked));
            }
            seen
        };
        assert_eq!(look(&mut app), (false, false), "far below the fold");
        app.types.anchor = 71;
        app.types.show_anchor = true;
        assert_eq!(look(&mut app), (true, true));
    }

    #[test]
    fn a_folder_with_no_assemblies_loads_as_empty_not_as_an_error() {
        let dir = std::env::temp_dir().join(format!("gamegene-types-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("readme.txt"), b"not a dll").unwrap();
        std::fs::write(dir.join("Broken.dll"), b"not a pe").unwrap();
        let loaded = load_managed(&dir);
        assert!(loaded.set.assemblies().is_empty());
        assert_eq!(loaded.report.failed.len(), 1, "the bad .dll is reported");
        assert_eq!(loaded.report.failed[0].0, "Broken");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
