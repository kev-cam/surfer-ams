use std::collections::HashMap;

use egui::{Id, Pos2};
use eyre::{Result, WrapErr as _};
use num::bigint::ToBigInt as _;
use num::{BigInt, BigUint, One, ToPrimitive, Zero};
use serde::{Deserialize, Serialize};
use surfer_translation_types::{TranslationPreference, Translator, VariableValue};
use tracing::{error, info, warn};

use crate::annotation::{Annotatable, Annotation};
use crate::annotation_list::AnnotationGroup;
use crate::data_container::DataContainer;
use crate::displayed_item::{
    DisplayedDivider, DisplayedFieldRef, DisplayedGroup, DisplayedItem, DisplayedItemRef,
    DisplayedStream, DisplayedTimeLine, DisplayedVariable,
};
use crate::displayed_item_tree::{DisplayedItemTree, ItemIndex, TargetPosition, VisibleItemIndex};
use crate::graphics::{Graphic, GraphicId};
use crate::item_drawing_info::ItemDrawingInfo;
use crate::transaction_container::{StreamScopeRef, TransactionRef, TransactionStreamRef};
use crate::transactions::calculate_rows_of_stream;
use crate::translation::{DynTranslator, TranslatorList, VariableInfoExt};
use crate::variable_name_type::VariableNameType;
use crate::viewport::Viewport;
use crate::wave_container::{
    AnalogCacheKey, ScopeRef, ScopeRefExt as _, VariableMeta, VariableRef, VariableRefExt,
    WaveContainer,
};
use crate::wave_source::{WaveFormat, WaveSource};
use crate::wellen::LoadSignalsCmd;
use ftr_parser::types::{StreamId, Transaction};
use itertools::Itertools;
use std::fmt::Formatter;
use std::ops::Not;

pub const PER_SCROLL_EVENT: f32 = 50.0;
pub const SCROLL_EVENTS_PER_PAGE: f32 = 20.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ScopeType {
    WaveScope(ScopeRef),
    StreamScope(StreamScopeRef),
}

impl std::fmt::Display for ScopeType {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            ScopeType::WaveScope(w) => w.fmt(f),
            ScopeType::StreamScope(s) => s.fmt(f),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct WaveData {
    #[serde(skip, default = "DataContainer::__new_empty")]
    pub inner: DataContainer,
    pub source: WaveSource,
    pub format: WaveFormat,
    pub active_scope: Option<ScopeType>,
    /// Root items (variables, dividers, ...) to display
    pub items_tree: DisplayedItemTree,
    pub displayed_items: HashMap<DisplayedItemRef, DisplayedItem>,
    /// Tracks the consecutive displayed item refs
    pub display_item_ref_counter: usize,
    pub viewports: Vec<Viewport>,
    pub cursor: Option<BigInt>,
    pub markers: HashMap<u8, BigInt>,
    #[serde(default)]
    pub selected_annotation: Option<Id>,

    #[serde(default)]
    pub annotations: Vec<Annotation>,
    pub annotation_groups: Vec<AnnotationGroup>, // List of unique group names
    pub annotation_list_visible: bool,
    #[serde(default)]
    pub annotation_counter: i32,
    pub last_active_viewport_idx: usize,
    #[serde(skip, default)]
    pub(crate) annotation_menu_pos: Option<Pos2>,
    #[serde(skip, default)]
    pub annotation_menu_time: Option<BigInt>,

    pub focused_item: Option<VisibleItemIndex>,
    pub focused_transaction: (Option<TransactionRef>, Option<Transaction>),
    pub default_variable_name_type: VariableNameType,
    pub scroll_offset: f32,
    pub display_variable_indices: bool,
    pub graphics: HashMap<GraphicId, Graphic>,
    /// The unit of the ticks kept here (cursor, markers, annotations,
    /// graphics): one tick is `10^view_exp` s, the view unit of the Super-VCD
    /// store they were set on.  None: they count the file's own timescale
    /// (every other format, and every state saved before stores had a view
    /// unit).  A store's view unit can change while its run is followed, and
    /// a state can be applied to a store that has got another one since it
    /// was saved: the ticks are rescaled then (`SystemState::sync_view_unit`).
    #[serde(default)]
    pub view_exp: Option<i32>,
    /// These are just stored during operation, so no need to serialize
    #[serde(skip)]
    pub drawing_infos: Vec<ItemDrawingInfo>,
    /// Cache signature for `drawing_infos`.
    #[serde(skip)]
    pub(crate) drawing_infos_signature: Option<u64>,
    #[serde(skip)]
    pub total_height: f32,
    #[serde(skip)]
    pub old_max_timestamp: Option<BigInt>,
    /// Generation counter for analog cache invalidation on waveform reload.
    #[serde(skip)]
    pub cache_generation: u64,
    /// Counts the times signals already loaded were replaced by newer data
    /// (a store followed in place).  An analog cache built before the last
    /// one is out of date, but of the same file: it is drawn until a newer
    /// one is ready (unlike one of another `cache_generation`, never drawn).
    #[serde(skip)]
    pub signal_generation: u64,
    /// Registry of in-flight analog cache builds for sharing.
    /// Cleared on waveform reload when generation changes.
    #[serde(skip)]
    pub inflight_caches:
        HashMap<AnalogCacheKey, std::sync::Arc<crate::analog_signal_cache::AnalogCacheEntry>>,
    /// Cached effective time offset, updated on waveform load and config change
    #[serde(skip, default)]
    pub(crate) cached_time_range: TimeRange,
    /// The histories of the spectra in the data (`spectrum`), built when
    /// asked for
    #[serde(skip, default)]
    pub(crate) spectrum_cache: crate::spectrum::HistoryCache,
}

/// `tick`, a count of `10^old_exp` s, as a count of `10^new_exp` s: multiplied
/// when the new unit is the finer one, else divided and rounded down.
pub(crate) fn rescale_tick(tick: &mut BigInt, old_exp: i32, new_exp: i32) {
    use num::Integer as _;
    let power = BigInt::from(10).pow(old_exp.abs_diff(new_exp));
    match new_exp.cmp(&old_exp) {
        std::cmp::Ordering::Less => *tick *= power,
        std::cmp::Ordering::Greater => *tick = tick.div_floor(&power),
        std::cmp::Ordering::Equal => {}
    }
}

#[derive(Debug, Clone)]
pub struct TimeRange {
    pub start: BigInt,
    pub end: BigInt,
}

impl TimeRange {
    #[must_use]
    pub fn length(&self) -> BigInt {
        &self.end - &self.start
    }
}

impl Default for TimeRange {
    fn default() -> Self {
        Self {
            start: BigInt::zero(),
            end: BigInt::one(),
        }
    }
}

fn select_preferred_translator(var: &VariableMeta, translators: &TranslatorList) -> String {
    let mut preferred: Vec<_> = translators
        .all_translators()
        .iter()
        .filter_map(|t| match t.translates(var) {
            Ok(TranslationPreference::Prefer) => Some(t.name()),
            Ok(TranslationPreference::Yes) => None,
            Ok(TranslationPreference::No) => None,
            Err(e) => {
                error!(
                    "Failed to check if {} translates {}\n{e:#?}",
                    t.name(),
                    var.var.full_path_string_no_index()
                );
                None
            }
        })
        .collect();
    if preferred.len() > 1 {
        // For a single bit that has other preferred translators in addition to "Bit", like enum,
        // we would like to select the other one.
        if var.num_bits == Some(1) {
            let bit = "Bit".to_string();
            preferred.retain(|x| x != &bit);
        } else {
            // Remove Signed from the list of preferred translators. This can happen for some SystemVerilog files which reports enums as signed.
            let signed = "Signed".to_string();
            preferred.retain(|x| x != &signed);
            if preferred.len() > 1 {
                // Remove Enum from the list of preferred translators. Probably there is an external translator that wants this.
                // TODO: Make it possible to detect external translators and use that there.
                let enum_translator = "Enum".to_string();
                preferred.retain(|x| x != &enum_translator);
            }
        }
        if preferred.len() > 1 {
            warn!(
                "More than one preferred translator for variable {} in scope {}: {}",
                var.var.name,
                var.var.path.full_name(),
                preferred.join(", ")
            );
            preferred.sort();
        }
    }
    // make sure we always pick the same translator, at least
    preferred
        .pop()
        .unwrap_or_else(|| translators.default.clone())
}

pub fn variable_translator<'a, F>(
    translator: Option<&String>,
    field: &[String],
    translators: &'a TranslatorList,
    meta: F,
) -> &'a DynTranslator
where
    F: FnOnce() -> Result<VariableMeta>,
{
    let translator_name = translator.cloned().unwrap_or_else(|| {
        if field.is_empty() {
            meta().as_ref().map_or_else(
                |e| {
                    warn!("{e:#?}");
                    translators.default.clone()
                },
                |meta| select_preferred_translator(meta, translators).clone(),
            )
        } else {
            translators.default.clone()
        }
    });

    (translators.get_translator(&translator_name)) as _
}

impl WaveData {
    #[must_use]
    pub fn update_with_waves(
        mut self,
        new_waves: Box<WaveContainer>,
        source: WaveSource,
        format: WaveFormat,
        translators: &TranslatorList,
        keep_unavailable: bool,
    ) -> (WaveData, Option<LoadSignalsCmd>) {
        let active_scope = self.active_scope.take().filter(|m| {
            if let ScopeType::WaveScope(w) = m {
                new_waves.scope_exists(w)
            } else {
                false
            }
        });
        let display_items = Self::update_displayed_items(
            &new_waves,
            &self.displayed_items,
            keep_unavailable,
            translators,
            &mut self.items_tree,
        );

        let old_max_timestamp = self.max_timestamp();
        let mut new_wavedata = WaveData {
            inner: DataContainer::Waves(*new_waves),
            source,
            format,
            active_scope,
            items_tree: self.items_tree,
            displayed_items: display_items,
            display_item_ref_counter: self.display_item_ref_counter,
            viewports: self.viewports,
            cursor: self.cursor.clone(),
            markers: self.markers.clone(),
            annotations: self.annotations.clone(),
            selected_annotation: None,
            annotation_groups: Vec::new(), // List of unique group names
            annotation_list_visible: false,
            annotation_counter: self.annotation_counter,
            last_active_viewport_idx: 0,
            annotation_menu_pos: None,
            annotation_menu_time: None,
            focused_item: self.focused_item,
            focused_transaction: self.focused_transaction,
            default_variable_name_type: self.default_variable_name_type,
            display_variable_indices: self.display_variable_indices,
            scroll_offset: self.scroll_offset,
            drawing_infos: vec![],
            drawing_infos_signature: None,
            graphics: HashMap::new(),
            // (the ticks carried over are still in the unit they were set
            // in: the body of the new waves says what it has)
            view_exp: self.view_exp,
            total_height: 0.,
            old_max_timestamp,
            cache_generation: self.cache_generation + 1, // Invalidate all existing caches
            signal_generation: 0,
            inflight_caches: HashMap::new(),
            cached_time_range: TimeRange::default(),
            spectrum_cache: crate::spectrum::HistoryCache::default(),
        };

        new_wavedata.update_metadata(translators);
        let load_commands = new_wavedata.load_waves();
        (new_wavedata, load_commands)
    }

    pub fn update_with_items(
        &mut self,
        new_items: &HashMap<DisplayedItemRef, DisplayedItem>,
        mut items_tree: DisplayedItemTree,
        translators: &TranslatorList,
    ) -> Option<LoadSignalsCmd> {
        self.displayed_items = Self::update_displayed_items(
            self.inner.as_waves().unwrap(),
            new_items,
            true,
            translators,
            &mut items_tree,
        );
        self.items_tree = items_tree;

        self.display_item_ref_counter = self
            .displayed_items
            .keys()
            .map(|dir| dir.0)
            .max()
            .unwrap_or(0);

        self.update_metadata(translators);
        self.load_waves()
    }

    /// Go through all signals and update the metadata for all signals
    ///
    /// Used after loading new waves, signals or switching a bunch of translators
    fn update_metadata(&mut self, translators: &TranslatorList) {
        for di in self.displayed_items.values_mut() {
            let DisplayedItem::Variable(displayed_variable) = di else {
                continue;
            };

            let meta = self
                .inner
                .as_waves()
                .unwrap()
                .variable_meta(&displayed_variable.variable_ref.clone())
                .unwrap();
            let translator =
                variable_translator(displayed_variable.get_format(&[]), &[], translators, || {
                    Ok(meta.clone())
                });
            let info = translator.variable_info(&meta).ok();

            match info {
                Some(info) => displayed_variable
                    .field_formats
                    .retain(|ff| info.has_subpath(&ff.field)),
                _ => displayed_variable.field_formats.clear(),
            }

            displayed_variable.downgrade_type_limits_if_unsupported(translator, &meta);
        }
    }

    /// Get the underlying wave container to load all signals that are being displayed
    ///
    /// This is needed for wave containers that lazy-load signals.
    fn load_waves(&mut self) -> Option<LoadSignalsCmd> {
        let variables = self.displayed_items.values().filter_map(|item| match item {
            DisplayedItem::Variable(r) => Some(&r.variable_ref),
            _ => None,
        });
        self.inner
            .as_waves_mut()
            .unwrap()
            .load_variables(variables)
            .expect("internal error: failed to load variables")
    }

    /// The note shown when the times on screen are not the exact times of
    /// the waveform but rounded to the unit of its time table (a Super-VCD
    /// store whose run does not fit its finest unit; see
    /// `WellenContainer::view_exact`): "Times rounded to 1 as".
    #[must_use]
    pub fn times_rounded_note(&self) -> Option<String> {
        let waves = self.inner.as_waves()?;
        (!waves.view_exact())
            .then(|| crate::tooltips::times_rounded_text(&self.inner.metadata().timescale))
    }

    /// Every tick kept here, from counts of `10^old_exp` s to counts of
    /// `10^new_exp` s (see [`rescale_tick`]): the cursor, the markers, the
    /// annotations and graphics, and the end of the run as it was
    /// (`old_max_timestamp`, for `update_viewports`).  Viewports are relative
    /// to the time range and need nothing; the time range itself is read
    /// from the waves again by `refresh_time_range`.
    ///
    /// The analog caches are of the old ticks (their samples, and the end
    /// they were built for): none of them is drawn again, in flight or not,
    /// as after a reload.
    pub(crate) fn rescale_time(&mut self, old_exp: i32, new_exp: i32) {
        if old_exp == new_exp {
            return;
        }
        let ticks = self
            .cursor
            .iter_mut()
            .chain(self.markers.values_mut())
            .chain(self.annotation_menu_time.iter_mut())
            .chain(self.old_max_timestamp.iter_mut());
        for tick in ticks {
            rescale_tick(tick, old_exp, new_exp);
        }
        for annotation in &mut self.annotations {
            annotation.rescale_time(old_exp, new_exp);
        }
        for graphic in self.graphics.values_mut() {
            graphic.rescale_time(old_exp, new_exp);
        }
        self.cache_generation += 1;
        self.inflight_caches.clear();
    }

    /// Needs to be called after `update_with`, once the new number of timestamps is available in
    /// the inner `WaveContainer`.
    pub fn update_viewports(&mut self) {
        if let Some(old_max_timestamp) = std::mem::take(&mut self.old_max_timestamp) {
            // FIXME: I'm not sure if Defaulting to 1 time step is the right thing to do if we
            // have none, but it does avoid some potentially nasty division by zero problems
            let new_max_timestamp = self
                .inner
                .max_timestamp()
                .unwrap_or_else(BigUint::one)
                .to_bigint()
                .unwrap();
            if new_max_timestamp != old_max_timestamp {
                let old_range = TimeRange {
                    start: self.cached_time_range.start.clone(),
                    end: old_max_timestamp,
                };
                for viewport in &mut self.viewports {
                    *viewport = viewport.clip_to(&old_range, &new_max_timestamp);
                }
            }
            self.cached_time_range.end = new_max_timestamp;
        }
    }

    fn update_displayed_items(
        waves: &WaveContainer,
        items: &HashMap<DisplayedItemRef, DisplayedItem>,
        keep_unavailable: bool,
        translators: &TranslatorList,
        items_tree: &mut DisplayedItemTree,
    ) -> HashMap<DisplayedItemRef, DisplayedItem> {
        items
            .iter()
            .filter_map(|(&id, i)| {
                let new = match i {
                    // keep without a change
                    DisplayedItem::Divider(_)
                    | DisplayedItem::Marker(_)
                    | DisplayedItem::TimeLine(_)
                    | DisplayedItem::Stream(_)
                    | DisplayedItem::Group(_) => Some((id, i.clone())),
                    DisplayedItem::Variable(s) => {
                        s.update(waves, keep_unavailable).map(|r| (id, r))
                    }
                    DisplayedItem::Placeholder(p) => {
                        match waves.update_variable_ref(&p.variable_ref) {
                            None => {
                                if keep_unavailable {
                                    Some((id, DisplayedItem::Placeholder(p.clone())))
                                } else {
                                    None
                                }
                            }
                            Some(new_variable_ref) => {
                                let Ok(meta) = waves
                                    .variable_meta(&new_variable_ref)
                                    .context("When updating")
                                    .map_err(|e| error!("{e:#?}"))
                                else {
                                    return Some((id, DisplayedItem::Placeholder(p.clone())));
                                };
                                let translator = variable_translator(
                                    p.format.as_ref(),
                                    &[],
                                    translators,
                                    || Ok(meta.clone()),
                                );
                                let info = translator.variable_info(&meta).unwrap();
                                Some((
                                    id,
                                    DisplayedItem::Variable(
                                        p.clone().into_variable(info, new_variable_ref),
                                    ),
                                ))
                            }
                        }
                    }
                };

                // remove element from item_tree if we are about to remove it from the displayed_items
                // we only remove variables or placeholders, so we don't have to think about traversing
                if new.is_none() {
                    let removed = items_tree.drain_recursive_if(|n| n.item_ref == id);
                    assert!(
                        removed.len() <= 1,
                        "more elements removed then should be possible"
                    );
                }

                new
            })
            .collect()
    }

    #[must_use]
    pub fn select_preferred_translator(
        &self,
        var: &VariableMeta,
        translators: &TranslatorList,
    ) -> String {
        select_preferred_translator(var, translators)
    }

    #[must_use]
    pub fn variable_translator<'a>(
        &'a self,
        field: &DisplayedFieldRef,
        translators: &'a TranslatorList,
    ) -> &'a DynTranslator {
        let Some(DisplayedItem::Variable(displayed_variable)) =
            self.displayed_items.get(&field.item)
        else {
            panic!("asking for translator for a non DisplayItem::Variable item")
        };

        variable_translator(
            displayed_variable.get_format(&field.field),
            &field.field,
            translators,
            || {
                self.inner
                    .as_waves()
                    .unwrap()
                    .variable_meta(&displayed_variable.variable_ref)
            },
        )
    }

    #[must_use]
    pub fn variable_translator_with_meta<'a>(
        &'a self,
        field: &DisplayedFieldRef,
        translators: &'a TranslatorList,
        meta: &VariableMeta,
    ) -> &'a DynTranslator {
        let Some(DisplayedItem::Variable(displayed_variable)) =
            self.displayed_items.get(&field.item)
        else {
            panic!("asking for translator for a non DisplayItem::Variable item")
        };

        variable_translator(
            displayed_variable.get_format(&field.field),
            &field.field,
            translators,
            || Ok(meta.clone()),
        )
    }

    pub fn add_variables(
        &mut self,
        translators: &TranslatorList,
        variables: Vec<VariableRef>,
        target_position: Option<TargetPosition>,
        update_display_names: bool,
        ignore_failures: bool,
        variable_name_type: Option<VariableNameType>,
    ) -> (Option<LoadSignalsCmd>, Vec<DisplayedItemRef>) {
        let mut indices = vec![];
        // load variables from waveform
        let res = match self
            .inner
            .as_waves_mut()
            .unwrap()
            .load_variables(variables.iter())
        {
            Err(e) => {
                error!("{e:#?}");
                return (None, indices);
            }
            Ok(res) => res,
        };

        // initialize translator and add display item
        let mut target_position = target_position
            .or_else(|| self.insert_position(self.focused_item))
            .unwrap_or(self.end_insert_position());
        for variable in variables {
            let Ok(meta) = self
                .inner
                .as_waves()
                .unwrap()
                .variable_meta(&variable)
                .context("When adding variable")
                .map_err(|e| error!("{e:#?}"))
            else {
                if ignore_failures {
                    continue;
                }
                return (res, indices);
            };

            let translator = variable_translator(None, &[], translators, || Ok(meta.clone()));
            let info = translator.variable_info(&meta).unwrap();

            let new_variable = DisplayedItem::Variable(DisplayedVariable {
                variable_ref: variable.clone(),
                info,
                color: None,
                background_color: None,
                display_name: variable.name.clone(),
                display_index: None,
                display_name_type: variable_name_type.unwrap_or(self.default_variable_name_type),
                manual_name: None,
                format: None,
                field_formats: vec![],
                height_scaling_factor: None,
                analog: None,
                unfolded_fields: ahash::AHashSet::new(),
                // (decided when the signal's data is in: see
                // `apply_analog_defaults`)
                analog_default_pending: true,
                compare_with: None,
            });

            indices.push(self.insert_item(new_variable, Some(target_position), true));
            target_position = TargetPosition {
                before: ItemIndex(target_position.before.0 + 1),
                level: target_position.level,
            }
        }

        if update_display_names {
            self.compute_variable_display_names();
        }
        (res, indices)
    }

    /// How a variable added since is shown when nobody has said: the row of
    /// a real signal that has level + slope events (`Signal::has_slopes`)
    /// becomes an analog one, `height` rows high unless a height was given.
    /// Such a signal moves between its events, which a row of texts cannot
    /// show.  The style is Step: a slope is drawn as the line it is in either
    /// style, and a level is held until the next event, which is what the
    /// store says of it.
    ///
    /// It is a default taken from the data and not kept with it.  It is
    /// decided for each variable added when the data of its signal says
    /// which it is: signals load after the variable is added, and a signal
    /// without a single change yet has no data to go by.  A signal with
    /// slopes is decided then.  One without is decided too, unless it can
    /// still get them (`WaveContainer::may_get_slopes`: a real signal of a
    /// store, whose run may be followed from its start, when it has only
    /// an initial level): that row waits, and becomes an analog one when
    /// the first slope has arrived.  Nothing else is touched: a plain real
    /// or a digital signal stays as it is, and so does a row the user has
    /// chosen for meanwhile, or one that comes from a saved state (see
    /// `DisplayedVariable::analog_default_pending`).
    ///
    /// True when a row was changed.
    pub fn apply_analog_defaults(&mut self, height: f32) -> bool {
        let Some(waves) = self.inner.as_waves() else {
            return false;
        };
        let mut changed = false;
        for item in self.displayed_items.values_mut() {
            let DisplayedItem::Variable(var) = item else {
                continue;
            };
            if !var.analog_default_pending {
                continue;
            }
            let Some(has_slopes) = waves.has_slopes(&var.variable_ref) else {
                continue; // not loaded yet
            };
            if !has_slopes {
                // levels so far: for good, or until the slopes come
                var.analog_default_pending = waves.may_get_slopes(&var.variable_ref);
                continue;
            }
            var.analog_default_pending = false;
            if var.analog.is_none() {
                var.analog = Some(crate::displayed_item::AnalogVarState::new(
                    crate::displayed_item::AnalogSettings {
                        render_style: crate::displayed_item::AnalogRenderStyle::Step,
                        y_axis_scale: crate::displayed_item::AnalogYAxisScale::Viewport,
                        ..Default::default()
                    },
                ));
                if var.height_scaling_factor.is_none() {
                    var.height_scaling_factor = Some(height);
                }
                changed = true;
            }
        }
        changed
    }

    /// Remove a single item, it's legal to call this function with an invalid ID
    pub fn remove_displayed_item(&mut self, id: DisplayedItemRef) {
        let Some(idx) = self
            .items_tree
            .iter()
            .enumerate()
            .find(|(_, node)| node.item_ref == id)
            .map(|(idx, _)| ItemIndex(idx))
        else {
            return;
        };

        let focused_item_ref = self
            .focused_item
            .and_then(|vidx| self.items_tree.get_visible(vidx))
            .map(|node| node.item_ref);

        for removed_ref in self.items_tree.remove_recursive(idx) {
            if let Some(DisplayedItem::Marker(m)) = self.displayed_items.remove(&removed_ref) {
                self.markers.remove(&m.idx);
            }

            self.annotations
                .retain(|annotation| !annotation.is_attached(&removed_ref));
        }

        self.focused_item = focused_item_ref.and_then(|focused_item_ref| {
            match self
                .items_tree
                .iter_visible()
                .find_position(|node| node.item_ref == focused_item_ref)
                .map(|(vidx, _)| VisibleItemIndex(vidx))
            {
                Some(vidx) => Some(vidx),
                None if self
                    .focused_item
                    .and_then(|focused_vidx| self.items_tree.to_displayed(focused_vidx))
                    .is_some() =>
                {
                    Some(self.focused_item.unwrap())
                }
                None => self
                    .items_tree
                    .iter_visible()
                    .count()
                    .checked_sub(1)
                    .map(VisibleItemIndex),
            }
        });
    }

    pub fn add_divider(&mut self, name: Option<String>, vidx: Option<VisibleItemIndex>) {
        self.insert_item(
            DisplayedItem::Divider(DisplayedDivider {
                color: None,
                background_color: None,
                name,
            }),
            self.insert_position(vidx),
            true,
        );
    }

    pub fn add_timeline(&mut self, vidx: Option<VisibleItemIndex>) {
        self.insert_item(
            DisplayedItem::TimeLine(DisplayedTimeLine {
                color: None,
                background_color: None,
                name: None,
            }),
            self.insert_position(vidx),
            true,
        );
    }

    pub fn add_group(
        &mut self,
        name: String,
        target_position: Option<TargetPosition>,
    ) -> DisplayedItemRef {
        self.insert_item(
            DisplayedItem::Group(DisplayedGroup {
                name,
                color: None,
                background_color: None,
                content: vec![],
                is_open: false,
            }),
            target_position,
            true,
        )
    }

    pub fn select_annotation(&mut self, id: Option<Id>) {
        self.selected_annotation = id;
    }

    pub fn add_generator(&mut self, gen_ref: TransactionStreamRef) {
        let Some(gen_id) = gen_ref.gen_id else { return };
        let Some(transactions) = self.inner.as_transactions_mut() else {
            return;
        };
        let is_empty = {
            let Some(generator) = transactions.get_generator(gen_id) else {
                return;
            };
            generator.transactions.is_empty()
        };
        if is_empty {
            info!("(Generator {gen_id}) Loading transactions into memory!");
            match transactions
                .inner
                .load_stream_into_memory(gen_ref.stream_id)
            {
                Ok(()) => info!("(Generator {gen_id}) Finished loading transactions!"),
                Err(_) => return,
            }
        }

        let mut last_times_on_row = vec![(BigUint::ZERO, BigUint::ZERO)];
        let Some(generator) = transactions.get_generator(gen_id) else {
            return;
        };
        calculate_rows_of_stream(&generator.transactions, &mut last_times_on_row);

        let new_gen = DisplayedItem::Stream(DisplayedStream {
            display_name: gen_ref.name.clone(),
            transaction_stream_ref: gen_ref,
            color: None,
            background_color: None,
            manual_name: None,
            rows: last_times_on_row.len(),
        });

        self.insert_item(new_gen, None, true);
    }

    pub fn add_stream(&mut self, stream_ref: TransactionStreamRef) {
        if self
            .inner
            .as_transactions_mut()
            .unwrap()
            .get_stream(stream_ref.stream_id)
            .unwrap()
            .transactions_loaded
            .not()
        {
            info!("(Stream) Loading transactions into memory!");
            match self
                .inner
                .as_transactions_mut()
                .unwrap()
                .inner
                .load_stream_into_memory(stream_ref.stream_id)
            {
                Ok(()) => info!(
                    "(Stream {}) Finished loading transactions!",
                    stream_ref.stream_id
                ),
                Err(_) => return,
            }
        }

        let stream = self
            .inner
            .as_transactions()
            .unwrap()
            .get_stream(stream_ref.stream_id)
            .unwrap();
        let mut last_times_on_row = vec![(BigUint::ZERO, BigUint::ZERO)];

        for gen_id in &stream.generators {
            let generator = self
                .inner
                .as_transactions()
                .unwrap()
                .get_generator(*gen_id)
                .unwrap();
            calculate_rows_of_stream(&generator.transactions, &mut last_times_on_row);
        }

        let new_stream = DisplayedItem::Stream(DisplayedStream {
            display_name: stream_ref.name.clone(),
            transaction_stream_ref: stream_ref,
            color: None,
            background_color: None,
            manual_name: None,
            rows: last_times_on_row.len(),
        });

        self.insert_item(new_stream, None, true);
    }

    pub fn add_all_streams(&mut self) {
        let mut streams: Vec<(StreamId, String)> = vec![];
        for stream in self.inner.as_transactions().unwrap().get_streams() {
            streams.push((stream.id, stream.name.clone()));
        }

        for (id, name) in streams
            .into_iter()
            .sorted_by(|a, b| numeric_sort::cmp(&a.1, &b.1))
        {
            self.add_stream(TransactionStreamRef::new_stream(id, name));
        }
    }

    /// Return an insert position based on item
    ///
    /// If an item is passed, and it is
    /// - an unfolded group, insert index is to the first element of the group
    /// - a folded group, insert index is to before the next sibling (if exists)
    /// - otherwise insert index is past it on the same level
    #[must_use]
    pub fn insert_position(&self, vidx: Option<VisibleItemIndex>) -> Option<TargetPosition> {
        let vidx = vidx?;
        let item_index = self.items_tree.to_displayed(vidx)?;
        let node = self.items_tree.get(item_index)?;
        let item = self.displayed_items.get(&node.item_ref)?;

        // TODO add get_next_sibling to tree?
        let (before, level) = match item {
            DisplayedItem::Group(..) if node.unfolded => (item_index.0 + 1, node.level + 1),
            DisplayedItem::Group(..) => {
                let next_idx = self.items_tree.to_displayed(VisibleItemIndex(vidx.0 + 1));
                match next_idx {
                    Some(idx) => (idx.0, node.level),
                    None => (self.items_tree.len(), node.level),
                }
            }
            _ => (item_index.0 + 1, node.level),
        };
        Some(TargetPosition {
            before: ItemIndex(before),
            level,
        })
    }

    /// Return insert position as last item
    #[must_use]
    pub fn end_insert_position(&self) -> TargetPosition {
        TargetPosition {
            before: ItemIndex(self.items_tree.len()),
            level: 0,
        }
    }

    #[must_use]
    pub fn index_for_ref_or_focus(&self, item_ref: Option<DisplayedItemRef>) -> Option<ItemIndex> {
        if let Some(item_ref) = item_ref {
            self.items_tree
                .iter()
                .enumerate()
                .find_map(|(idx, node)| (node.item_ref == item_ref).then_some(ItemIndex(idx)))
        } else if let Some(focused_item) = self.focused_item {
            self.items_tree
                .get_visible_extra(focused_item)
                .map(|info| info.idx)
        } else {
            None
        }
    }

    /// Insert item after item vidx if Some(vidx).
    /// If None, insert in relation to focused item (see [`Self::insert_position()`]).
    /// If nothing is selected, fall back to appending.
    /// Focus on the inserted item if there was a focused item.
    pub(crate) fn insert_item(
        &mut self,
        new_item: DisplayedItem,
        target_position: Option<TargetPosition>,
        move_focus: bool,
    ) -> DisplayedItemRef {
        let target_position = target_position
            .or_else(|| self.insert_position(self.focused_item))
            .unwrap_or_else(|| self.end_insert_position());

        let item_ref = self.next_displayed_item_ref();
        let insert_index = self
            .items_tree
            .insert_item(item_ref, target_position)
            .unwrap();
        self.displayed_items.insert(item_ref, new_item);
        if move_focus {
            self.focused_item = self.focused_item.and_then(|_| {
                self.items_tree
                    .iter_visible_extra()
                    .find_map(|info| (info.idx == insert_index).then_some(info.vidx))
            });
        }
        self.items_tree.xselect_all_visible(false);
        item_ref
    }

    pub fn go_to_cursor_if_not_in_view(&mut self) -> bool {
        if let Some(cursor) = self.cursor.clone() {
            let range = self.time_range().clone();
            self.viewports[0].go_to_cursor_if_not_in_view(&cursor, &range)
        } else {
            false
        }
    }

    #[inline]
    #[must_use]
    pub fn numbered_marker_location(&self, idx: u8, viewport: &Viewport, view_width: f32) -> f32 {
        let range = self.time_range();
        viewport.pixel_from_time(self.numbered_marker_time(idx), view_width, range)
    }

    #[inline]
    #[must_use]
    pub fn numbered_marker_time(&self, idx: u8) -> &BigInt {
        self.markers.get(&idx).unwrap()
    }

    #[must_use]
    pub fn viewport_all(&self) -> Viewport {
        Viewport::new()
    }

    pub fn remove_placeholders(&mut self) {
        let removed_refs = self.items_tree.drain_recursive_if(|node| {
            matches!(
                self.displayed_items.get(&node.item_ref),
                Some(DisplayedItem::Placeholder(_))
            )
        });
        for removed_ref in removed_refs {
            self.displayed_items.remove(&removed_ref);
        }
    }

    #[inline]
    #[must_use]
    pub fn any_displayed(&self) -> bool {
        !self.displayed_items.is_empty()
    }

    pub(crate) fn drawing_bottom(&self) -> Option<f32> {
        self.drawing_infos.last().map(ItemDrawingInfo::bottom)
    }

    pub(crate) fn drawing_bottom_at(&self, offset: f32) -> Option<f32> {
        self.drawing_infos.last().map(|info| info.bottom_at(offset))
    }

    /// Return drawing infos overlapping the visible range.
    ///
    /// `drawing_infos` is sorted by both `top()` and `bottom()`, so use binary search to determine the start and end.
    pub(crate) fn visible_drawing_infos(
        &self,
        visible_top: f32,
        visible_bottom: f32,
    ) -> std::slice::Iter<'_, ItemDrawingInfo> {
        let start = self
            .drawing_infos
            .partition_point(|drawing_info| drawing_info.bottom() < visible_top);
        let end = self.drawing_infos[start..]
            .partition_point(|drawing_info| drawing_info.top() <= visible_bottom)
            + start;

        self.drawing_infos[start..end].iter()
    }

    /// Find the top-most of the currently visible items.
    ///
    /// Returns the index of the item currently at the top of the visible area.
    #[must_use]
    pub fn get_top_item(&self) -> usize {
        if self.drawing_infos.is_empty() {
            return 0;
        }
        // `drawing_infos` is offset-free (canonical): the first row is always at y = 0, so
        // the visible top is simply the scroll offset.
        let visible_top = self.scroll_offset;

        // Sorted by `top()`, so binary search for the first row at or past `visible_top`.
        self.drawing_infos
            .partition_point(|di| di.top() < visible_top - 1.) // 1px margin for floating-point errors
            .min(self.drawing_infos.len() - 1)
    }

    /// Find the drawing info of the row at a given (canvas-local) y-location.
    #[must_use]
    pub(crate) fn drawing_info_at_y(&self, y: f32) -> Option<&ItemDrawingInfo> {
        if self.drawing_bottom()? <= y {
            return None;
        }
        // Sorted by `top()`, so binary search for the last row at or before `y`.
        let idx = self.drawing_infos.partition_point(|di| di.top() <= y);
        idx.checked_sub(1).map(|i| &self.drawing_infos[i])
    }

    /// Find the item at a given (canvas-local) y-location.
    #[must_use]
    pub(crate) fn get_item_at_y(&self, y: f32) -> Option<VisibleItemIndex> {
        self.drawing_info_at_y(y).map(ItemDrawingInfo::vidx)
    }

    /// Returns the displayed item reference located at the given canvas y-coordinate.
    #[must_use]
    pub(crate) fn item_ref_at_canvas_y(&self, y: f32) -> Option<DisplayedItemRef> {
        let vidx = self.get_item_at_y(y)?;
        let node = self.items_tree.get_visible(vidx)?;
        Some(node.item_ref)
    }

    /// Returns the displayed item reference and drawing info of the row at the given canvas
    /// y-coordinate, in a single lookup.
    #[must_use]
    pub(crate) fn item_and_drawing_info_at_y(
        &self,
        y: f32,
    ) -> Option<(DisplayedItemRef, &ItemDrawingInfo)> {
        let info = self.drawing_info_at_y(y)?;
        let node = self.items_tree.get_visible(info.vidx())?;
        Some((node.item_ref, info))
    }

    pub fn scroll_to_item(&mut self, idx: usize) {
        if self.drawing_infos.is_empty() {
            return;
        }
        // `drawing_infos` is offset-free (canonical): the first row is always at y = 0, so
        // the last row's bottom is the total content height.
        let content_height = self.drawing_bottom().unwrap();

        // Don't scroll if all content fits in viewport
        let max_scroll = content_height - self.total_height;
        if max_scroll <= 0.0 {
            return;
        }

        let item_y = self
            .drawing_infos
            .get(idx)
            .unwrap_or_else(|| self.drawing_infos.last().unwrap())
            .top();

        // Clamp scroll to valid range: [0, max_scroll]
        self.scroll_offset = item_y.clamp(0.0, max_scroll);
    }

    /// Set cursor at next (or previous, if `next` is false) transition of `variable`.
    ///
    /// If `skip_zero` is true, use the next transition to a non-zero value.
    pub fn set_cursor_at_transition(
        &mut self,
        next: bool,
        variable: Option<VisibleItemIndex>,
        skip_zero: bool,
    ) {
        if let Some(vidx) = variable.or(self.focused_item)
            && let Some(cursor) = &self.cursor
            && let Some(DisplayedItem::Variable(variable)) = &self
                .items_tree
                .get_visible(vidx)
                .and_then(|node| self.displayed_items.get(&node.item_ref))
            && let Some(wave_container) = self.inner.as_waves()
            && let Ok(Some(res)) = wave_container.query_variable(
                &variable.variable_ref,
                &cursor.to_biguint().unwrap_or_default(),
            )
        {
            if next {
                if let Some(ref time) = res.next {
                    let stime = time.to_bigint();
                    if stime.is_some() {
                        self.cursor.clone_from(&stime);
                    }
                } else {
                    // No next transition, go to end
                    if let Some(end_time) = self.max_timestamp() {
                        self.cursor = Some(end_time);
                    } else {
                        warn!(
                            "Set cursor at transition: No timestamp count even though waveforms should be loaded"
                        );
                    }
                }
            } else if let Some(stime) = res.current.unwrap().0.to_bigint() {
                let bigone = BigInt::from(1);
                // Check if we are on a transition
                if stime == *cursor && *cursor >= bigone {
                    // If so, subtract cursor position by one
                    if let Ok(Some(newres)) = self.inner.as_waves().unwrap().query_variable(
                        &variable.variable_ref,
                        &(cursor - bigone).to_biguint().unwrap_or_default(),
                    ) && let Some(current) = newres.current
                    {
                        let newstime = current.0.to_bigint();
                        if newstime.is_some() {
                            self.cursor.clone_from(&newstime);
                        }
                    }
                } else {
                    self.cursor = Some(stime);
                }
            }

            // if zero edges should be skipped
            if skip_zero {
                // check if the next transition is 0, if so and requested, go to
                // next positive transition
                if let Some(time) = &self.cursor {
                    let next_value = self.inner.as_waves().unwrap().query_variable(
                        &variable.variable_ref,
                        &time.to_biguint().unwrap_or_default(),
                    );
                    if next_value.is_ok_and(|r| {
                        r.is_some_and(|r| {
                            r.current.is_some_and(|v| match v.1 {
                                VariableValue::BigUint(v) => v.is_zero(),
                                VariableValue::String(_) => false,
                            })
                        })
                    }) {
                        self.set_cursor_at_transition(next, Some(vidx), false);
                    }
                }
            }
        }
    }

    pub fn next_displayed_item_ref(&mut self) -> DisplayedItemRef {
        self.display_item_ref_counter += 1;
        self.display_item_ref_counter.into()
    }

    /// Returns the maximum timestamp in the current waves.
    ///
    /// For now, this adjusts the maximum timestamp as returned by wave
    /// sources if it has 0 time. This is done to avoid having
    /// to consider what happens with the viewport.
    #[must_use]
    pub fn max_timestamp(&self) -> Option<BigInt> {
        self.inner
            .max_timestamp()
            .filter(|r| !r.is_zero())
            .and_then(|r| r.to_bigint())
    }

    /// Returns the maximum timestamp in the current waves.
    ///
    /// This is like `max_timestamp` but will always return at least 1.
    #[must_use]
    pub fn safe_max_timestamp(&self) -> BigInt {
        self.max_timestamp().unwrap_or_else(BigInt::one)
    }

    /// Returns the cached time range (start offset and end timestamp).
    #[must_use]
    pub(crate) fn time_range(&self) -> &TimeRange {
        &self.cached_time_range
    }

    /// Updates the cached time range based on current config
    pub fn refresh_time_range(&mut self, enable_time_offset: bool) {
        let start = if enable_time_offset {
            self.inner
                .min_timestamp()
                .map_or_else(BigInt::zero, |ts| ts.to_bigint().unwrap())
        } else {
            BigInt::zero()
        };
        self.cached_time_range = TimeRange {
            start,
            end: self.safe_max_timestamp(),
        };
    }

    #[must_use]
    pub fn get_displayed_item_index(
        &self,
        item_ref: &DisplayedItemRef,
    ) -> Option<VisibleItemIndex> {
        // TODO check where this is called since it could now fail...
        self.items_tree
            .iter_visible()
            .enumerate()
            .find_map(|(vidx, node)| {
                if node.item_ref == *item_ref {
                    Some(VisibleItemIndex(vidx))
                } else {
                    None
                }
            })
    }

    /// Takes in an analog cache build that has ended (`entry` is ready, or
    /// its build failed).  It is no longer in flight; a newer build of the
    /// same key registered meanwhile stays registered.  A cache that is ready
    /// goes to every displayed variable of its key that is waiting for one or
    /// draws an older one, also when the signals have moved on again since
    /// the build started: the row advances, and the next draw asks again.
    pub fn analog_cache_built(
        &mut self,
        entry: &std::sync::Arc<crate::analog_signal_cache::AnalogCacheEntry>,
    ) {
        if self
            .inflight_caches
            .get(&entry.cache_key)
            .is_some_and(|registered| std::sync::Arc::ptr_eq(registered, entry))
        {
            self.inflight_caches.remove(&entry.cache_key);
        }
        if !entry.is_ready() || entry.generation != self.cache_generation {
            return;
        }
        for item in self.displayed_items.values_mut() {
            let DisplayedItem::Variable(var) = item else {
                continue;
            };
            let Some(analog) = var.analog.as_mut() else {
                continue;
            };
            let replace = analog.cache.as_ref().is_some_and(|current| {
                current.cache_key == entry.cache_key
                    && current.generation == entry.generation
                    && !std::sync::Arc::ptr_eq(current, entry)
                    && (!current.is_ready() || current.signal_generation < entry.signal_generation)
            });
            if replace {
                analog.cache = Some(entry.clone());
            }
        }
    }

    /// True when no analog variable has a cache entry made from signals that
    /// have been replaced since (a store followed in place): such a row draws
    /// what is out of date, or says "Building" for a build that gave nothing,
    /// and the next draw asks for a newer cache.  An entry of the signals as
    /// they are counts as current also when it is not ready: it is being
    /// built (see `inflight_caches`), or its build gave nothing (a signal
    /// without a change) and nothing is to come.
    #[must_use]
    pub fn analog_caches_current(&self) -> bool {
        self.displayed_items.values().all(|item| {
            let DisplayedItem::Variable(var) = item else {
                return true;
            };
            var.analog
                .as_ref()
                .and_then(|analog| analog.cache.as_ref())
                .is_none_or(|entry| {
                    entry.generation != self.cache_generation
                        || entry.signal_generation == self.signal_generation
                })
        })
    }

    /// Apply `update` to the variables `target` names: the one given, or the
    /// focused one and those selected
    pub fn update_targets(
        &mut self,
        target: crate::message::MessageTarget<crate::displayed_item_tree::VisibleItemIndex>,
        mut update: impl FnMut(&mut crate::displayed_item::DisplayedVariable),
    ) {
        let mut refs = vec![];
        match target {
            crate::message::MessageTarget::Explicit(vidx) => {
                refs.extend(self.items_tree.get_visible(vidx).map(|node| node.item_ref));
            }
            crate::message::MessageTarget::CurrentSelection => {
                refs.extend(
                    self.focused_item
                        .and_then(|focused| self.items_tree.get_visible(focused))
                        .map(|node| node.item_ref),
                );
                refs.extend(
                    self.items_tree
                        .iter_visible_selected()
                        .map(|node| node.item_ref),
                );
            }
        }
        refs.sort_unstable();
        refs.dedup();
        for item_ref in refs {
            if let Some(DisplayedItem::Variable(var)) = self.displayed_items.get_mut(&item_ref) {
                update(var);
            }
        }
    }

    /// Spawn async worker to build analog cache.
    ///
    /// Worker holds Arc clone.
    pub fn build_analog_cache_async(
        &self,
        entry: std::sync::Arc<crate::analog_signal_cache::AnalogCacheEntry>,
        variable_ref: &VariableRef,
        translator: crate::translation::AnyTranslator,
        sender: &std::sync::mpsc::Sender<crate::message::Message>,
    ) -> Option<()> {
        let wave_container = self.inner.as_waves()?;
        let meta = wave_container.variable_meta(variable_ref).ok()?.clone();

        let max_timestamp = self.max_timestamp()?.to_u64()?;

        let accessor = wave_container.signal_accessor(entry.cache_key.0).ok()?;
        // (what a tick is worth: the slopes of real signals are per second)
        let tick = wave_container.analog_tick();

        let sender_clone = sender.clone();
        crate::async_util::perform_work(move || {
            let result = crate::analog_signal_cache::AnalogSignalCache::build(
                accessor,
                &translator,
                &meta,
                max_timestamp,
                None,
                tick,
            );

            let msg = match result {
                Some(cache) => crate::message::Message::AnalogCacheBuilt {
                    entry: entry.clone(),
                    result: Ok(cache),
                },
                None => crate::message::Message::AnalogCacheBuilt {
                    entry: entry.clone(),
                    result: Err("Failed to build analog cache".into()),
                },
            };

            crate::OUTSTANDING_TRANSACTIONS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _ = sender_clone.send(msg);

            if let Some(ctx) = crate::EGUI_CONTEXT.read().unwrap().as_ref() {
                ctx.request_repaint();
            }
        });

        Some(())
    }

    pub fn set_active_scope(&mut self, scope: Option<ScopeType>) -> Option<()> {
        if let Some(scope) = scope {
            let scope = if let ScopeType::StreamScope(StreamScopeRef::Empty(name)) = scope {
                let inner = self.inner.as_transactions()?;
                ScopeType::StreamScope(StreamScopeRef::new_stream_from_name(inner, name))
            } else {
                scope
            };

            if self.inner.scope_exists(&scope) {
                self.active_scope = Some(scope);
            } else {
                warn!("Setting active scope to {scope} which does not exist");
            }
        } else {
            // Set to top-level scope
            self.active_scope = None;
        }
        Some(())
    }

    /// The window/tab title to show when this waveform is loaded, e.g. "foo.vcd - Surfer".
    #[must_use]
    pub(crate) fn window_title(&self) -> String {
        let name = self.source.title_name().or_else(|| {
            let scope_names = self
                .inner
                .root_scopes()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>();
            (!scope_names.is_empty()).then(|| scope_names.join(", "))
        });
        crate::wave_source::format_window_title(name.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data_container::DataContainer;
    use crate::displayed_item_tree::DisplayedItemTree;
    use crate::item_drawing_info::{DividerDrawingInfo, ItemDrawingInfo};
    use crate::viewport::Viewport;
    use crate::wave_source::{WaveFormat, WaveSource};

    fn wave_data_with_rows() -> WaveData {
        WaveData {
            inner: DataContainer::Empty,
            source: WaveSource::Data,
            format: WaveFormat::Vcd,
            active_scope: None,
            items_tree: DisplayedItemTree::new(),
            displayed_items: HashMap::new(),
            display_item_ref_counter: 0,
            viewports: vec![Viewport::new()],
            cursor: None,
            markers: HashMap::new(),
            selected_annotation: None,
            annotations: Vec::new(),
            annotation_groups: Vec::new(),
            annotation_list_visible: false,
            annotation_counter: 0,
            last_active_viewport_idx: 0,
            annotation_menu_pos: None,
            annotation_menu_time: None,
            focused_item: None,
            focused_transaction: (None, None),
            default_variable_name_type: VariableNameType::Local,
            scroll_offset: 80.0,
            display_variable_indices: false,
            graphics: HashMap::new(),
            drawing_infos: vec![
                ItemDrawingInfo::Divider(DividerDrawingInfo {
                    vidx: VisibleItemIndex(0),
                    top: 120.0,
                    bottom: 140.0,
                }),
                ItemDrawingInfo::Divider(DividerDrawingInfo {
                    vidx: VisibleItemIndex(1),
                    top: 140.0,
                    bottom: 160.0,
                }),
            ],
            drawing_infos_signature: None,
            total_height: 40.0,
            old_max_timestamp: None,
            view_exp: None,
            cache_generation: 0,
            signal_generation: 0,
            inflight_caches: HashMap::new(),
            cached_time_range: TimeRange {
                start: BigInt::from(0),
                end: BigInt::from(0),
            },
            spectrum_cache: crate::spectrum::HistoryCache::default(),
        }
    }

    #[test]
    fn get_item_at_y_finds_correct_item() {
        let waves = wave_data_with_rows();

        assert_eq!(waves.get_item_at_y(125.0), Some(VisibleItemIndex(0)));
        assert_eq!(waves.get_item_at_y(145.0), Some(VisibleItemIndex(1)));
        assert_eq!(waves.get_item_at_y(165.0), None);
    }

    #[test]
    fn get_item_at_y_is_not_shifted_by_scroll_offset() {
        let waves = wave_data_with_rows();

        assert_eq!(waves.get_item_at_y(125.0), Some(VisibleItemIndex(0)));
        assert_eq!(waves.get_item_at_y(145.0), Some(VisibleItemIndex(1)));
    }

    #[test]
    fn visible_drawing_infos_returns_overlapping_rows() {
        let waves = wave_data_with_rows();

        let visible = waves
            .visible_drawing_infos(140.0, 150.0)
            .map(ItemDrawingInfo::vidx)
            .collect::<Vec<_>>();

        assert_eq!(visible, vec![VisibleItemIndex(0), VisibleItemIndex(1)]);
    }

    #[test]
    fn visible_drawing_infos_includes_boundary_rows() {
        let waves = wave_data_with_rows();

        let visible = waves
            .visible_drawing_infos(140.0, 140.0)
            .map(ItemDrawingInfo::vidx)
            .collect::<Vec<_>>();

        assert_eq!(visible, vec![VisibleItemIndex(0), VisibleItemIndex(1)]);
    }
}
