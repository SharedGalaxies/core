//! All the packages of one Shared Space.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use sg_modules::RequirementId;

use crate::package::Package;

/// The packages that run in a Shared Space, and who decides what.
///
/// A package claims a question, such as `visitor.say`, with `decides` in its `module.toml`. If
/// several packages claim the same one, the creator has to say in which order they are asked, so that
/// this is never left to chance.
#[derive(Clone, Debug, Default)]
pub struct Program {
    /// Every package comes after those that it imports, except in a circle.
    pub(crate) packages: Vec<Arc<Package>>,
    /// The packages that decide each question, the first one first.
    pub(crate) deciders: BTreeMap<String, Vec<usize>>,
    /// Claims that the creator turned down: a question and a package.
    turned_down: Vec<(String, String)>,
    /// The packages that are not for everyone, each with the modules that it is there for.
    optional: BTreeMap<String, BTreeSet<String>>,
}

/// Why packages cannot run together.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProgramError {
    #[error("there are two packages `{0}`")]
    DuplicatePackage(String),
    #[error("`{package}` uses the code of `{missing}`, which is not there")]
    MissingPackage { package: String, missing: String },
    #[error("`{package}` uses the code of `{library}`, which has no `main` script")]
    NoMainScript { package: String, library: String },
    #[error(
        "{} all want to decide `{question}`. List them in the order in which they are asked, as in \
         `\"{question}\" = [{}]`, and leave out those that have no say",
        quoted(.claimants, '`'), quoted(.claimants, '"')
    )]
    Conflict {
        question: String,
        claimants: Vec<String>,
    },
    #[error("`{package}` is listed for `{question}`, which it does not decide")]
    NoClaim { question: String, package: String },
    #[error("`{package}` is listed twice for `{question}`")]
    ListedTwice { question: String, package: String },
}

fn quoted(names: &[String], quote: char) -> String {
    let names: Vec<String> = names.iter().map(|n| format!("{quote}{n}{quote}")).collect();
    names.join(", ")
}

impl Program {
    /// `decisions` is the creator's order of packages for each question. It settles every question
    /// with more than one claimant. A claimant that is not listed has no say.
    pub fn new(
        packages: impl IntoIterator<Item = Arc<Package>>,
        decisions: &BTreeMap<String, Vec<String>>,
    ) -> Result<Self, ProgramError> {
        let mut by_id = BTreeMap::new();
        for package in packages {
            let id = package.id.clone();
            if by_id.insert(id.clone(), package).is_some() {
                return Err(ProgramError::DuplicatePackage(id));
            }
        }
        for package in by_id.values() {
            for import in package.imported_packages() {
                let id = package.id.clone();
                let Some(library) = by_id.get(import) else {
                    let missing = import.to_owned();
                    return Err(ProgramError::MissingPackage {
                        package: id,
                        missing,
                    });
                };
                if library.main.is_none() {
                    let library = import.to_owned();
                    return Err(ProgramError::NoMainScript {
                        package: id,
                        library,
                    });
                }
            }
        }
        let mut program = Self {
            packages: in_order(&by_id),
            ..Self::default()
        };
        program.settle(decisions)?;
        Ok(program)
    }

    /// Keeps the packages that a space uses only for some to the visitors who have one of the modules
    /// that each is loaded for, as in [`ResolvedSpace::optional_modules`]. Every other package is for
    /// everyone, unless it is bound to a galaxy.
    ///
    /// [`ResolvedSpace::optional_modules`]: sg_modules::ResolvedSpace::optional_modules
    pub fn with_optional(
        mut self,
        optional: &BTreeMap<RequirementId, BTreeSet<RequirementId>>,
    ) -> Self {
        let names = |ids: &BTreeSet<RequirementId>| ids.iter().map(ToString::to_string).collect();
        let optional = optional.iter();
        self.optional = optional
            .map(|(package, modules)| (package.to_string(), names(modules)))
            .collect();
        self
    }

    /// The modules of which a visitor has to have one for a package to have to do with it. `None` if
    /// the package is for everyone.
    pub(crate) fn is_for(&self, package: usize) -> Option<BTreeSet<String>> {
        let package = &self.packages[package];
        if package.is_origin_bound {
            return Some([package.id.clone()].into());
        }
        self.optional.get(&package.id).cloned()
    }

    fn settle(&mut self, decisions: &BTreeMap<String, Vec<String>>) -> Result<(), ProgramError> {
        let mut claims: BTreeMap<&String, Vec<usize>> = BTreeMap::new();
        for (index, package) in self.packages.iter().enumerate() {
            for question in &package.decides {
                claims.entry(question).or_default().push(index);
            }
        }
        for (question, order) in decisions {
            let claimants = claims.remove(question).unwrap_or_default();
            let mut chosen = Vec::new();
            for package in order {
                let (question, package) = (question.clone(), package.clone());
                let index = claimants.iter().find(|i| self.packages[**i].id == package);
                match index {
                    None => return Err(ProgramError::NoClaim { question, package }),
                    Some(index) if chosen.contains(index) => {
                        return Err(ProgramError::ListedTwice { question, package });
                    }
                    Some(index) => chosen.push(*index),
                }
            }
            for index in claimants.iter().filter(|index| !chosen.contains(index)) {
                let package = self.packages[*index].id.clone();
                self.turned_down.push((question.clone(), package));
            }
            self.deciders.insert(question.clone(), chosen);
        }
        for (question, claimants) in claims {
            if claimants.len() > 1 {
                let ids = claimants.iter().map(|i| self.packages[*i].id.clone());
                return Err(ProgramError::Conflict {
                    question: question.clone(),
                    claimants: ids.collect(),
                });
            }
            self.deciders.insert(question.clone(), claimants);
        }
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.packages.is_empty()
    }

    /// Whether any package has a say in a question.
    pub fn decides(&self, question: &str) -> bool {
        let deciders = self.deciders.get(question);
        deciders.is_some_and(|packages| !packages.is_empty())
    }

    /// The questions in which some package has a say.
    pub fn questions(&self) -> impl Iterator<Item = &str> {
        let decided = self.deciders.iter().filter(|(_, by)| !by.is_empty());
        decided.map(|(question, _)| question.as_str())
    }

    /// The questions and packages that claim them in vain, because the creator chose others.
    pub fn turned_down(&self) -> &[(String, String)] {
        &self.turned_down
    }

    pub(crate) fn index_of(&self, id: &str) -> Option<usize> {
        self.packages.iter().position(|package| package.id == id)
    }
}

fn in_order(packages: &BTreeMap<String, Arc<Package>>) -> Vec<Arc<Package>> {
    fn visit(
        id: &str,
        packages: &BTreeMap<String, Arc<Package>>,
        seen: &mut BTreeSet<String>,
        order: &mut Vec<Arc<Package>>,
    ) {
        let Some(package) = packages.get(id) else {
            return;
        };
        if !seen.insert(id.to_owned()) {
            return;
        }
        let needs = package.needs();
        for needed in needs.requires.iter().chain(&needs.optional) {
            visit(needed.as_str(), packages, seen, order);
        }
        order.push(package.clone());
    }
    let (mut seen, mut order) = (BTreeSet::new(), Vec::new());
    for id in packages.keys() {
        visit(id, packages, &mut seen, &mut order);
    }
    order
}
