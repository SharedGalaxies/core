//! How the effects of an Origin Runner become state of a Shared Space, all of them or none.

use sg_proto::{ScenePerformance, StateShown};
use sg_runner::{AgreedEffect, Effect, SymbolRef, WindowStyle};

use super::gameplay::{check_id, BuffLooks, Shown, MAX_LABEL_CHARS};
use super::scene::{refused, visitor_gone};
use super::*;

/// What a commit caused.
#[derive(Clone, Debug, Default, PartialEq)]
#[must_use]
pub struct Committed {
    pub deliveries: Vec<Delivery>,
    /// What each effect did, in their order. Of an attribute it is what it changed by, which is less than
    /// was asked for at its maximum or at 0. Empty for a repeat of any but the last transaction.
    pub applied: Vec<Effect>,
    /// Whether the transaction was applied before, so that nothing came of it this time.
    pub is_repeat: bool,
}

/// The window of an Origin Runner that a visitor answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunnerWindow {
    pub origin_galaxy_id: String,
    pub window: String,
}

/// What a state is called that stands for a buff. Galaxies call their buffs whatever they like, at any
/// length, so that the name says only which one it is. Case makes no difference.
pub(super) fn state_name(buff: &SymbolRef) -> String {
    let name = format!("{}\0{}", buff.origin, buff.name).to_ascii_lowercase();
    format!("runner/buff/{}", &sha256_hex(name.as_bytes())[..32])
}

/// What players read of a buff that nobody has a label for.
fn label_of(buff: &SymbolRef) -> String {
    let readable = buff.name.chars().filter(|char| !char.is_control());
    readable.take(MAX_LABEL_CHARS).collect()
}

pub(super) fn subject_of(subject: sg_runner::Subject) -> Subject {
    match subject {
        sg_runner::Subject::Visitor(id) => Subject::Visit(id),
        sg_runner::Subject::Object(id) => Subject::Entity(id),
    }
}

fn visitor_of(subject: sg_runner::Subject) -> Result<u64, ErrorResponse> {
    match subject {
        sg_runner::Subject::Visitor(id) => Ok(id),
        sg_runner::Subject::Object(_) => Err(refused("only visitors have windows and messages")),
    }
}

impl Space {
    /// Applies what the Runner of `origin` proposed in a transaction. If one effect is refused, none of
    /// them applies. A transaction applies once: transactions of a Runner are numbered upwards, and
    /// one that is not above the last is a repeat.
    ///
    /// With `prepared`, which [`Self::prepare`] returned, it applies only if it does exactly that. The
    /// space may have changed since, and others have been told what to expect.
    pub fn commit(
        &mut self,
        origin: &str,
        tx_id: u64,
        effects: &[AgreedEffect],
        prepared: Option<&[Effect]>,
        now: Instant,
    ) -> Result<Committed, ErrorResponse> {
        if let Some(repeat) = self.repeat_of(origin, tx_id) {
            return Ok(repeat);
        }
        let before = self.changeable();
        let done = self.apply_all(origin, effects, now);
        let done = done.and_then(|done| match prepared {
            Some(prepared) if prepared != done.applied => Err(refused(
                "the space has changed since the transaction was prepared",
            )),
            _ => Ok(done),
        });
        match &done {
            Ok(done) => {
                let last = (tx_id, done.applied.clone());
                self.gameplay.last_commits.insert(origin.to_owned(), last);
            }
            Err(_) => self.take_back(before),
        }
        done
    }

    /// What [`Self::commit`] would apply, or why it would not. The space stays as it is.
    pub fn prepare(
        &mut self,
        origin: &str,
        tx_id: u64,
        effects: &[AgreedEffect],
        now: Instant,
    ) -> Result<Vec<Effect>, ErrorResponse> {
        if let Some(repeat) = self.repeat_of(origin, tx_id) {
            return Ok(repeat.applied);
        }
        let before = self.changeable();
        self.is_rehearsing = true;
        let done = self.apply_all(origin, effects, now);
        self.is_rehearsing = false;
        self.take_back(before);
        done.map(|done| done.applied)
    }

    fn repeat_of(&self, origin: &str, tx_id: u64) -> Option<Committed> {
        let (last, applied) = self.gameplay.last_commits.get(origin)?;
        (tx_id <= *last).then(|| Committed {
            applied: match tx_id == *last {
                true => applied.clone(),
                false => Vec::new(),
            },
            is_repeat: true,
            ..Default::default()
        })
    }

    /// Everything that effects change.
    fn changeable(&self) -> (BTreeMap<Subject, Shown>, BTreeMap<u64, SuiSessions>) {
        let visits = self.visits.iter();
        let suis = visits.map(|(id, visit)| (*id, visit.suis.clone()));
        (self.gameplay.shown.clone(), suis.collect())
    }

    fn take_back(&mut self, (shown, suis): (BTreeMap<Subject, Shown>, BTreeMap<u64, SuiSessions>)) {
        self.gameplay.shown = shown;
        for (id, suis) in suis {
            if let Some(visit) = self.visits.get_mut(&id) {
                visit.suis = suis;
            }
        }
    }

    fn apply_all(
        &mut self,
        origin: &str,
        effects: &[AgreedEffect],
        now: Instant,
    ) -> Result<Committed, ErrorResponse> {
        let mut done = Committed::default();
        for effect in effects {
            let mut applied = effect.effect.clone();
            let sent = self.apply(origin, effect, &mut applied, now)?;
            done.deliveries.extend(sent);
            done.applied.push(applied);
        }
        Ok(done)
    }

    /// Applies one effect, and leaves in `applied` what it did.
    fn apply(
        &mut self,
        origin: &str,
        agreed: &AgreedEffect,
        applied: &mut Effect,
        now: Instant,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        let AgreedEffect {
            effect,
            label,
            views,
        } = agreed;
        let subject = subject_of(effect.target());
        match effect {
            Effect::BuffApplied { buff, seconds, .. } => {
                let looks: BuffLooks = views.as_ref().map(|views| {
                    let looks = views.iter().map(|(visit_id, view)| {
                        let buff = view.as_deref().and_then(Effect::symbol);
                        (*visit_id, buff.cloned())
                    });
                    looks.collect()
                });
                let state = StateShown {
                    name: state_name(buff),
                    active: true,
                    label: match label.as_str() {
                        "" => label_of(buff),
                        label => label.to_owned(),
                    },
                    seconds: *seconds,
                    buff_crc: buff.crc,
                    ..Default::default()
                };
                let buff = Some((origin.to_owned(), effect.clone()));
                self.show_looks(subject, state, buff, looks, now)
            }
            Effect::BuffRemoved { buff, .. } => {
                let state = StateShown {
                    name: state_name(buff),
                    ..Default::default()
                };
                self.show_state(subject, state, now)
            }
            Effect::AttributeChanged {
                attribute, amount, ..
            } => {
                let shown = self.gameplay.attribute(subject, attribute);
                let shown = shown.ok_or_else(|| {
                    refused(format!("the space shows no attribute `{attribute}` of it"))
                })?;
                if !amount.is_finite() {
                    return Err(refused("an attribute changes by a finite number"));
                }
                let current = (shown.current + amount).min(shown.maximum).max(0.0);
                if let Effect::AttributeChanged { amount, .. } = applied {
                    *amount = current - shown.current;
                }
                let change = AttributeChange {
                    name: attribute.clone(),
                    shown: Some((current, None)),
                    label: None,
                };
                self.show_attributes(subject, vec![change])
            }
            Effect::FlyText { .. } | Effect::EffectPlayed { .. } => self.show_once(agreed),
            Effect::Message { target, text } => {
                let visit_id = visitor_of(*target)?;
                self.origin_of(visit_id).ok_or_else(visitor_gone)?;
                self.notice(text, Some(&[visit_id]))
            }
            Effect::WindowOpened { target, window, .. } => {
                let visit_id = visitor_of(*target)?;
                let window = RunnerWindow {
                    origin_galaxy_id: origin.to_owned(),
                    window: window.clone(),
                };
                self.open_runner_window(visit_id, window, prompt_of(effect)?)
            }
            Effect::WindowClosed { target, window } => {
                let visit_id = visitor_of(*target)?;
                let window = RunnerWindow {
                    origin_galaxy_id: origin.to_owned(),
                    window: window.clone(),
                };
                self.close_runner_window(visit_id, &window)
            }
            // The space has nothing to show for it. It goes back to the Runner with the rest.
            Effect::Custom { name, .. } => {
                check_id("the effect", &name.to_ascii_lowercase())?;
                self.place_of(subject).map(|_| Vec::new())
            }
        }
    }

    /// Shows something that does not stay to those nearby, to each as they are to see it.
    fn show_once(&self, agreed: &AgreedEffect) -> Result<Vec<Delivery>, ErrorResponse> {
        let place = self.place_of(subject_of(agreed.effect.target()))?;
        let range = self.sight();
        let near = self.present(None, |visit| self.distance(&place, visit) <= range);
        let mut deliveries = Vec::new();
        let mut by_view: Vec<(&Effect, Vec<u64>)> = Vec::new();
        for visit_id in near.into_values().flatten() {
            let view = match &agreed.views {
                None => Some(&agreed.effect),
                Some(views) => views.get(&visit_id).and_then(Option::as_deref),
            };
            let Some(view) = view else { continue };
            match by_view.iter_mut().find(|(known, _)| *known == view) {
                Some((_, visits)) => visits.push(visit_id),
                None => by_view.push((view, vec![visit_id])),
            }
        }
        for (view, visits) in by_view {
            let subject = subject_of(view.target());
            deliveries.extend(match view {
                Effect::FlyText { text, color, .. } => {
                    self.show_fly_text(subject, text, *color, Some(&visits))?
                }
                Effect::EffectPlayed { effect, .. } => {
                    let (visit_id, entity_id) = Subject::ids(Some(subject));
                    let performance = ScenePerformance {
                        visit_id,
                        entity_id,
                        effect: effect.clone(),
                        ..Default::default()
                    };
                    self.perform(performance, Some(&visits))?
                }
                _ => return Err(refused("an effect is shown as another of its kind")),
            });
        }
        Ok(deliveries)
    }

    /// Opens a window of a Runner, in place of the one that it calls the same.
    fn open_runner_window(
        &mut self,
        visit_id: u64,
        window: RunnerWindow,
        prompt: SuiPrompt,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        prompt.check_size()?;
        let mut deliveries = self.close_runner_window(visit_id, &window)?;
        let visit = self.visits.get_mut(&visit_id).ok_or_else(visitor_gone)?;
        let open = visit.suis.open_for_runner(prompt, window)?;
        deliveries.push(Delivery::new(&visit.origin_galaxy_id, visit_id, open));
        Ok(deliveries)
    }

    /// Closes a window of a Runner, if the visitor has yet to answer it.
    fn close_runner_window(
        &mut self,
        visit_id: u64,
        window: &RunnerWindow,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        let visit = self.visits.get_mut(&visit_id).ok_or_else(visitor_gone)?;
        let Some(sui_id) = visit.suis.of_runner(window) else {
            return Ok(Vec::new());
        };
        let close = visit.suis.close(visit_id, sui_id)?;
        let origin = &visit.origin_galaxy_id;
        Ok(vec![Delivery::new(origin, visit_id, close)])
    }
}

/// The window that an effect opens.
fn prompt_of(effect: &Effect) -> Result<SuiPrompt, ErrorResponse> {
    let Effect::WindowOpened {
        style,
        title,
        prompt,
        items,
        max_length,
        ok,
        cancel,
        ..
    } = effect.clone()
    else {
        return Err(refused("the effect opens no window"));
    };
    let (ok_label, cancel_label) = (ok, cancel);
    Ok(match style {
        WindowStyle::Message => SuiPrompt::MessageBox {
            title,
            prompt,
            ok_label,
            cancel_label,
        },
        WindowStyle::List => SuiPrompt::ListBox {
            title,
            prompt,
            items,
            ok_label,
            cancel_label,
        },
        WindowStyle::Input => SuiPrompt::InputBox {
            title,
            prompt,
            max_input_length: max_length,
            ok_label,
            cancel_label,
        },
    })
}
