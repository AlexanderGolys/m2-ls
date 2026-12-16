//! Static type inference over the canonical object facts.
//!
//! This module does not evaluate Macaulay2. It queries the active object
//! environment only to answer conservative type and dispatch questions.

use tower_lsp::lsp_types::Position;

use crate::builtin_index::{CallableInfo, MethodSignature};
use crate::object_registry::{
    ObjectId, ObjectKnowledge, ObjectName, ObjectRegistry, ObjectRegistryView, TypeId,
};

/// The types `Core` defines, declared as their tree.
mod core_type;
/// Exact result types and upward-closed subtype families.
mod type_range;

pub use core_type::CoreType;
pub use type_range::{Type, TypeRange};

/// Possible result types inferred for a source expression.
pub type InferredType = TypeRange;

/// Evidence available for one nominal subtype question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtypeEvidence {
    /// The available evidence establishes the subtype relationship.
    Proven,
    /// The available evidence rules out the subtype relationship.
    Disproven,
    /// No narrower static result can be established.
    Unknown,
}

/// One statically known option key and literal value at a call site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiteralOption {
    /// Name of the callable option being checked.
    pub option: ObjectName,
    /// Value represented by this expression or semantic fact.
    pub value: ObjectName,
}

/// The semantic facts analysis needs from an external object registry.
///
/// Keeping this as a narrow trait decouples the analysis engine from registry
/// storage and resolution order. The complete [`ObjectRegistry`], an ordered
/// package view, and syntax-only test knowledge all implement the same contract.
pub trait TypeKnowledge: ObjectKnowledge + PositionedTypeKnowledge {
    /// Whether a later package inclusion shadows a global source definition of
    /// `name` made at `source_position`.
    fn shadows_source(&self, _name: &ObjectName, _source_position: Position) -> bool {
        false
    }

    /// Whether another workspace file supplied `object`. Its record carries
    /// none of the methods the workspace installs on it, so its method list
    /// proves nothing missing: `rod = method()` in one file and
    /// `rod Expression := …` in another leave `rod`'s record without methods.
    fn is_source_object(&self, _object: &ObjectId) -> bool {
        false
    }

    /// Available proof that the child type belongs to the parent's subtype family.
    fn subtype_evidence(&self, child: &ObjectName, parent: &ObjectName) -> SubtypeEvidence {
        let Some((child, parent)) = self
            .resolve_type_id(child)
            .zip(self.resolve_type_id(parent))
        else {
            return SubtypeEvidence::Unknown;
        };
        if self.is_subtype_id(&child, &parent) {
            SubtypeEvidence::Proven
        } else {
            SubtypeEvidence::Disproven
        }
    }

    /// Whether the available evidence proves that the child belongs to the parent subtype family.
    fn is_subtype(&self, child: &ObjectName, parent: &ObjectName) -> bool {
        self.subtype_evidence(child, parent) == SubtypeEvidence::Proven
    }

    /// Whether the type `class` is proven to descend from the Core type
    /// `ancestor`, so that its instances are instances of `ancestor`.
    fn descends_from(&self, class: &ObjectName, ancestor: CoreType) -> bool {
        self.descent_evidence(class, ancestor) == SubtypeEvidence::Proven
    }

    /// What is known of whether the type `class` descends from `ancestor`.
    fn descent_evidence(&self, class: &ObjectName, ancestor: CoreType) -> SubtypeEvidence {
        self.subtype_evidence(class, &ancestor.object_name())
    }
}

/// Supplies the object environment effective at one source position.
pub trait PositionedTypeKnowledge {
    /// Object and type knowledge positioned at one source location.
    type Knowledge<'a>: TypeKnowledge + PositionedTypeKnowledge
    where
        Self: 'a;

    /// Creates a knowledge view reflecting bindings and imports at this source position.
    fn at_position(&self, position: Position) -> Self::Knowledge<'_>;
}

impl<T: PositionedTypeKnowledge + ?Sized> PositionedTypeKnowledge for &T {
    type Knowledge<'a>
        = T::Knowledge<'a>
    where
        Self: 'a;

    fn at_position(&self, position: Position) -> Self::Knowledge<'_> {
        T::at_position(self, position)
    }
}

impl PositionedTypeKnowledge for ObjectRegistry {
    type Knowledge<'a> = ObjectRegistryView<'a>;

    fn at_position(&self, position: Position) -> Self::Knowledge<'_> {
        self.at(position)
    }
}

impl PositionedTypeKnowledge for ObjectRegistryView<'_> {
    type Knowledge<'a>
        = Self
    where
        Self: 'a;

    fn at_position(&self, position: Position) -> Self::Knowledge<'_> {
        self.at(position)
    }
}

impl TypeKnowledge for ObjectRegistry {
    fn is_source_object(&self, object: &ObjectId) -> bool {
        ObjectRegistry::is_source_object(self, object)
    }
}

impl TypeKnowledge for ObjectRegistryView<'_> {
    fn shadows_source(&self, name: &ObjectName, source_position: Position) -> bool {
        ObjectRegistryView::shadows_source(self, name, source_position)
    }

    fn is_source_object(&self, object: &ObjectId) -> bool {
        ObjectRegistryView::is_source_object(self, object)
    }
}

impl<T: TypeKnowledge + ?Sized> TypeKnowledge for &T {
    fn shadows_source(&self, name: &ObjectName, source_position: Position) -> bool {
        T::shadows_source(self, name, source_position)
    }

    fn is_source_object(&self, object: &ObjectId) -> bool {
        T::is_source_object(self, object)
    }
}

impl CallableInfo {
    /// Resolve a method's effective codomain and whether it is specialized.
    pub fn effective_codomain<'a>(
        &'a self,
        method: &'a MethodSignature,
    ) -> Option<(&'a TypeId, bool)> {
        method
            .codomain
            .as_ref()
            .map(|codomain| (codomain, true))
            .or_else(|| {
                self.typical_value
                    .as_ref()
                    .map(|codomain| (codomain, false))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_subtype_holds_for_the_immediate_parent_edge() {
        // Regression: the corpus `ancestors` field omits the immediate parent, so
        // a lattice built from it alone made `is_subtype(child, parent)` succeed
        // only reflexively (`new Type` worked, `new SelfInitializingType` did not).
        let builtins = ObjectRegistry::load(crate::catalog::test_corpus());

        // Direct parent edges (verified against M2): SelfInitializingType <: Type,
        // Array <: VisibleList.
        let subtype = |child: &str, parent: &str| {
            builtins.is_subtype(&ObjectName::new(child), &ObjectName::new(parent))
        };
        assert!(subtype("SelfInitializingType", "Type"));
        assert!(subtype("Array", "VisibleList"));
        // Transitive edges still hold, and unrelated types stay unrelated.
        assert!(subtype("Array", "Thing"));
        assert!(!subtype("Array", "Type"));
    }
}
