use std::cmp::Ordering;
use std::collections::HashSet;
use std::hash::Hash;
use std::ops::{BitAnd, BitOr};
use std::sync::Arc;

use crate::object_registry::{ObjectName, TypeId, TypeStore};

use super::{SubtypeEvidence, TypeRole};

/// Shared textual identity used for resolved type ancestry comparisons.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TypeKey(Arc<str>);

impl TypeKey {
    /// Constructs a type representation from its resolved canonical identity.
    fn from_id(type_id: &TypeId) -> Self {
        Self(Arc::from(type_id.object().name()))
    }

    /// Constructs an unresolved type key from its source-visible name.
    fn from_name(name: &ObjectName) -> Self {
        Self(Arc::from(name.name()))
    }
}

/// A named type together with its resolved identity and ancestry evidence.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Type {
    /// Name used to resolve and present this item.
    name: ObjectName,
    /// Canonical identity retained when this type was resolved.
    identity: Option<TypeId>,
    /// Resolved ancestor identities used for subtype comparisons.
    ancestry: Arc<[TypeKey]>,
}

impl Type {
    /// Constructs nominal type evidence containing the named type and the root Thing class.
    pub fn direct(name: ObjectName) -> Self {
        let thing = TypeKey::from_name(&ObjectName::new("Thing"));
        let type_key = TypeKey::from_name(&name);
        let ancestry = if thing == type_key {
            vec![thing]
        } else {
            vec![thing, type_key]
        };
        Self {
            name,
            identity: None,
            ancestry: ancestry.into(),
        }
    }

    /// Constructs a type representation from its resolved canonical identity.
    pub fn from_id(
        name: ObjectName,
        type_id: TypeId,
        types: &(impl TypeStore + ?Sized),
    ) -> Option<Self> {
        let mut ancestry = Vec::new();
        let mut current = type_id.clone();
        let mut visited = HashSet::new();
        loop {
            if !visited.insert(current.clone()) {
                return None;
            }
            ancestry.push(TypeKey::from_id(&current));
            let parent = types.parent_type_id(&current)?;
            if parent == current {
                break;
            }
            current = parent;
        }
        ancestry.reverse();
        Some(Self {
            name,
            identity: Some(type_id),
            ancestry: ancestry.into(),
        })
    }

    /// Name used to identify this value in source and catalog lookups.
    pub fn name(&self) -> &ObjectName {
        &self.name
    }
}

impl PartialOrd for Type {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        if self == other {
            return Some(Ordering::Equal);
        }
        if other.ancestry.starts_with(&self.ancestry) {
            return Some(Ordering::Less);
        }
        if self.ancestry.starts_with(&other.ancestry) {
            return Some(Ordering::Greater);
        }
        None
    }
}

/// A union of exact types and upward-closed subtype families.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TypeRange {
    /// Known exact type points included in this range.
    exact: HashSet<Type>,
    /// Minimal roots of the upward-closed subtype families included in this range.
    generators: HashSet<Type>,
}

impl TypeRange {
    /// An empty result range representing an expression that does not return normally.
    pub fn diverges() -> Self {
        Self::default()
    }

    /// A range containing only the named runtime class.
    pub fn exact(name: &str) -> Self {
        Self::exact_type(Type::direct(ObjectName::new(name)))
    }

    /// A range containing exactly the supplied class name.
    pub fn exact_from_id(name: ObjectName) -> Self {
        Self::exact_type(Type::direct(name))
    }

    /// A range containing exactly the supplied resolved type point.
    pub fn exact_type(point: Type) -> Self {
        Self {
            exact: HashSet::from([point]),
            generators: HashSet::new(),
        }
    }

    /// A range containing the named class and its possible subtypes.
    pub fn upward(name: &str) -> Self {
        Self::upward_type(Type::direct(ObjectName::new(name)))
    }

    /// An upward-closed range rooted at the supplied class name.
    pub fn upward_from_id(name: ObjectName) -> Self {
        Self::upward_type(Type::direct(name))
    }

    /// An upward-closed range rooted at the supplied resolved type.
    pub fn upward_type(generator: Type) -> Self {
        Self {
            exact: HashSet::new(),
            generators: HashSet::from([generator]),
        }
    }

    /// An unconstrained result range when no narrower type evidence is available.
    pub fn unknown() -> Self {
        Self::upward("Thing")
    }

    /// Whether the range says nothing about the value: it reaches up to
    /// `Thing`, which every value is.
    pub fn is_unknown(&self) -> bool {
        let top = TypeRole::Thing.object_name();
        self.generators
            .iter()
            .any(|generator| *generator.name() == top)
    }

    /// This range without the class `leaf`, which has no subclasses: a range
    /// `ZZ | Nothing` without `Nothing` is `ZZ`. A family rooted above `leaf`
    /// keeps it, as a `Thing` stays a `Thing`.
    pub fn without_leaf(mut self, leaf: &ObjectName) -> Self {
        self.exact.retain(|point| point.name() != leaf);
        self.generators.retain(|generator| generator.name() != leaf);
        self
    }

    /// The sole named type when this range has a single expressible result.
    pub fn single(&self) -> Option<&ObjectName> {
        match (self.exact.len(), self.generators.len()) {
            (1, 0) => self.exact.iter().next().map(Type::name),
            (0, 1) => self.generators.iter().next().map(Type::name),
            _ => None,
        }
    }

    /// Canonical identity of the sole expressible type, when it was resolved.
    /// An unknown identity is not reconstructed from a potentially shadowed name.
    pub fn single_identity(&self) -> Option<&TypeId> {
        match (self.exact.len(), self.generators.len()) {
            (1, 0) => self.exact.iter().next()?.identity.as_ref(),
            (0, 1) => self.generators.iter().next()?.identity.as_ref(),
            _ => None,
        }
    }

    /// Exact type names included in this range.
    pub fn exact_points(&self) -> impl Iterator<Item = &ObjectName> {
        self.exact.iter().map(Type::name)
    }

    /// Type names whose subtype families contribute to this range.
    pub fn upward_generators(&self) -> impl Iterator<Item = &ObjectName> {
        self.generators.iter().map(Type::name)
    }

    /// Resolves stored names through the callback before comparing ancestry.
    pub fn resolved_by(mut self, mut resolve: impl FnMut(&ObjectName) -> Option<Type>) -> Self {
        let exact = std::mem::take(&mut self.exact)
            .into_iter()
            .map(|point| {
                if point.identity.is_some() {
                    point
                } else {
                    resolve(point.name()).unwrap_or(point)
                }
            })
            .collect::<Vec<_>>();
        let generators = std::mem::take(&mut self.generators)
            .into_iter()
            .map(|generator| {
                if generator.identity.is_some() {
                    generator
                } else {
                    resolve(generator.name()).unwrap_or(generator)
                }
            })
            .collect::<Vec<_>>();
        Self::new(exact, generators)
    }

    /// Formats the known result types as a compact user-facing label.
    pub fn label(&self) -> Option<String> {
        let mut names = self
            .exact
            .iter()
            .chain(&self.generators)
            .map(|ty| ty.name().name())
            .collect::<Vec<_>>();
        names.sort_unstable();
        (!names.is_empty()).then(|| names.join(" | "))
    }

    /// Formats this range with subtype markers when a compact label is available.
    pub fn subset_label(
        &self,
        has_strict_member_above: impl Fn(&ObjectName) -> bool,
    ) -> Option<String> {
        let mut names = self
            .generators
            .iter()
            .map(|generator| {
                if has_strict_member_above(generator.name()) {
                    format!("↑{}", generator.name().name())
                } else {
                    generator.name().name().to_string()
                }
            })
            .chain(
                self.exact
                    .iter()
                    .map(|point| point.name().name().to_string()),
            )
            .collect::<Vec<_>>();
        names.sort_unstable();
        (!names.is_empty()).then(|| names.join(" | "))
    }

    /// Combines the available subtype evidence to classify a candidate result.
    pub fn possibility_by(
        &self,
        candidate: &ObjectName,
        evidence: impl Fn(&ObjectName, &ObjectName) -> SubtypeEvidence,
    ) -> SubtypeEvidence {
        let mut result = SubtypeEvidence::Disproven;
        if self.exact.iter().any(|point| point.name() == candidate) {
            return SubtypeEvidence::Proven;
        }
        for generator in &self.generators {
            match evidence(candidate, generator.name()) {
                SubtypeEvidence::Proven => return SubtypeEvidence::Proven,
                SubtypeEvidence::Unknown => result = SubtypeEvidence::Unknown,
                SubtypeEvidence::Disproven => {}
            }
        }
        result
    }

    /// Whether every value of this range is an instance of `bound`.
    ///
    /// `Proven` when each exact class and each family lies within `bound`,
    /// as `ZZ | ↑Holder` within `Thing`. `Disproven` when none can: an exact
    /// class outside `bound`, and a family unrelated to it, which single
    /// inheritance makes disjoint from it, as `↑List` and `HashTable`.
    /// `Unknown` otherwise, as `↑Expression` and its subclass `Holder`, for
    /// an empty range, which has no values, and whenever a class involved
    /// has no resolved ancestry to compare.
    pub fn containment(&self, bound: &Type) -> SubtypeEvidence {
        let mut classes = self.exact.iter().chain(&self.generators).peekable();
        if classes.peek().is_none()
            || bound.identity.is_none()
            || classes.any(|class| class.identity.is_none())
        {
            return SubtypeEvidence::Unknown;
        }
        let within = |class: &Type| bound <= class;
        if self.exact.iter().chain(&self.generators).all(within) {
            SubtypeEvidence::Proven
        } else if !self.exact.iter().any(within)
            && self
                .generators
                .iter()
                .all(|family| family.partial_cmp(bound).is_none())
        {
            SubtypeEvidence::Disproven
        } else {
            SubtypeEvidence::Unknown
        }
    }

    /// Whether the value certainly has exactly the class named `class`.
    pub fn is_exactly(&self, class: &str) -> bool {
        self.generators.is_empty()
            && self.exact.len() == 1
            && self.exact.iter().all(|point| point.name().name() == class)
    }

    /// Constructs a canonical type range from exact points and subtype-family generators.
    fn new(
        exact: impl IntoIterator<Item = Type>,
        generators: impl IntoIterator<Item = Type>,
    ) -> Self {
        let mut range = Self::default();
        for point in exact {
            range.insert_exact(point);
        }
        for generator in generators {
            range.insert_generator(generator);
        }
        range
    }

    /// Tests membership in the represented selection or source extent.
    fn contains(&self, candidate: &Type) -> bool {
        self.exact.contains(candidate)
            || self
                .generators
                .iter()
                .any(|generator| generator <= candidate)
    }

    /// Adds an exact type point to the range without duplicating existing evidence.
    fn insert_exact(&mut self, point: Type) {
        if !self.contains(&point) {
            self.exact.insert(point);
        }
    }

    /// Adds a subtype-family generator while preserving the range's canonical form.
    fn insert_generator(&mut self, generator: Type) {
        if self
            .generators
            .iter()
            .any(|existing| existing <= &generator)
        {
            return;
        }
        self.exact.retain(|point| {
            !matches!(
                generator.partial_cmp(point),
                Some(Ordering::Less | Ordering::Equal)
            )
        });
        self.generators.retain(|existing| {
            !matches!(
                generator.partial_cmp(existing),
                Some(Ordering::Less | Ordering::Equal)
            )
        });
        self.generators.insert(generator);
    }
}

impl BitOr for TypeRange {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self::new(
            self.exact.into_iter().chain(rhs.exact),
            self.generators.into_iter().chain(rhs.generators),
        )
    }
}

impl BitAnd for TypeRange {
    type Output = Self;

    fn bitand(self, rhs: Self) -> Self {
        let mut intersection = Self::default();
        for point in &self.exact {
            if rhs.contains(point) {
                intersection.insert_exact(point.clone());
            }
        }
        for point in &rhs.exact {
            if self.contains(point) {
                intersection.insert_exact(point.clone());
            }
        }
        for left in &self.generators {
            for right in &rhs.generators {
                match left.partial_cmp(right) {
                    Some(Ordering::Less) => intersection.insert_generator(right.clone()),
                    Some(Ordering::Equal | Ordering::Greater) => {
                        intersection.insert_generator(left.clone());
                    }
                    None => {}
                }
            }
        }
        intersection
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ty(path: &[&str]) -> Type {
        Type {
            identity: None,
            name: ObjectName::new(*path.last().expect("type path")),
            ancestry: path
                .iter()
                .map(|name| TypeKey(Arc::from(*name)))
                .collect::<Vec<_>>()
                .into(),
        }
    }

    fn types(items: impl IntoIterator<Item = Type>) -> HashSet<Type> {
        items.into_iter().collect()
    }

    #[test]
    fn ancestry_is_ordered_from_thing_to_subtype() {
        let thing = ty(&["Thing"]);
        let list = ty(&["Thing", "VisibleList", "List"]);
        let mutable_list = ty(&["Thing", "VisibleList", "List", "MutableList"]);
        let array = ty(&["Thing", "VisibleList", "Array"]);

        assert!(thing < list);
        assert!(list < mutable_list);
        assert_eq!(list.partial_cmp(&array), None);
    }

    #[test]
    fn generators_are_normalized_to_minimal_incomparable_types() {
        let list = ty(&["Thing", "VisibleList", "List"]);
        let mutable_list = ty(&["Thing", "VisibleList", "List", "MutableList"]);
        let array = ty(&["Thing", "VisibleList", "Array"]);
        let range = TypeRange::new([], [mutable_list, list.clone(), array.clone()]);

        assert_eq!(range.generators, types([list, array]));
    }

    #[test]
    fn inserting_a_generator_removes_only_covered_exact_types() {
        let list = ty(&["Thing", "VisibleList", "List"]);
        let mutable_list = ty(&["Thing", "VisibleList", "List", "MutableList"]);
        let array = ty(&["Thing", "VisibleList", "Array"]);
        let sequence = ty(&["Thing", "VisibleList", "Sequence"]);
        let range = TypeRange::new(
            [mutable_list, array.clone(), sequence.clone()],
            [list.clone()],
        );

        assert_eq!(range.exact, types([array, sequence]));
        assert_eq!(range.generators, types([list]));
    }

    #[test]
    fn comparable_exact_types_remain_distinct_alternatives() {
        let list = ty(&["Thing", "VisibleList", "List"]);
        let mutable_list = ty(&["Thing", "VisibleList", "List", "MutableList"]);
        let range = TypeRange::new([list.clone(), mutable_list.clone()], []);

        assert_eq!(range.exact, types([list, mutable_list]));
    }

    #[test]
    fn union_preserves_incomparable_generators_without_widening() {
        let list = ty(&["Thing", "VisibleList", "List"]);
        let array = ty(&["Thing", "VisibleList", "Array"]);
        let sequence = ty(&["Thing", "VisibleList", "Sequence"]);
        let union = TypeRange::upward_type(list.clone()) | TypeRange::upward_type(array.clone());

        assert_eq!(union.generators, types([list, array]));
        assert!(!union.contains(&sequence));
    }

    #[test]
    fn intersection_of_incomparable_generators_is_empty() {
        let lists = TypeRange::upward_type(ty(&["Thing", "VisibleList", "List"]));
        let arrays = TypeRange::upward_type(ty(&["Thing", "VisibleList", "Array"]));

        assert_eq!(lists & arrays, TypeRange::default());
    }

    #[test]
    fn intersection_keeps_the_more_specific_comparable_generator() {
        let things = TypeRange::upward_type(ty(&["Thing"]));
        let lists = TypeRange::upward_type(ty(&["Thing", "VisibleList", "List"]));

        let intersection = things & lists.clone();

        assert_eq!(intersection, lists);
    }

    #[test]
    fn intersection_filters_exact_alternatives_by_a_generator() {
        let list = ty(&["Thing", "VisibleList", "List"]);
        let array = ty(&["Thing", "VisibleList", "Array"]);
        let alternatives = TypeRange::new([list.clone(), array], []);
        let lists = TypeRange::upward_type(list.clone());

        let intersection = alternatives & lists;

        assert_eq!(intersection.exact, types([list]));
        assert!(intersection.generators.is_empty());
    }
}
