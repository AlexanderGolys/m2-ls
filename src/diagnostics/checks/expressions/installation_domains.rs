//! What an installation may dispatch on. Macaulay2 records a method in the
//! hash table of each domain, so it refuses a domain that is no mutable hash
//! table: a number, a string, or an immutable table such as a module, an
//! instance of `ImmutableType`. A mutable table that is no type, as
//! `new MutableHashTable`, takes the method, but no call reaches it: a call
//! looks in the class of each argument, and `new` makes instances of types
//! only, so no value has the table as its class. A sequence given as the
//! whole domain is the list of domain types itself: with `s = (ZZ, ZZ)`,
//! `f s := …` installs the method `f(ZZ, ZZ)`.

use m2_syn::nodes::ExprAssign;

use super::ExpressionChecks;
use crate::analysis::{InferenceSession, TypeChecker};
use crate::diagnostics::catalog;
use crate::object_registry::ObjectRegistryView;
use crate::source::SourceNavigation;
use crate::syntax::{AssignmentSyntax, ExpressionSyntax};
use crate::typesystem::CoreType;

impl<'a> ExpressionChecks<'a, '_> {
    /// Spawns for each domain of the installation `assignment` that is
    /// unbound (`E22`), that Macaulay2 refuses (`E28`), or that is a mutable
    /// table no value has as its class (`E01`). A domain naming a type, a
    /// sequence of domain types given as the whole domain, or a domain whose
    /// class is not known well enough, passes.
    pub fn installation_domains(
        &mut self,
        assignment: &ExprAssign,
        knowledge: &ObjectRegistryView<'_>,
    ) {
        let domains = assignment.parts().installation_domains();
        let Some(position) = self.context.source.position_for_syntax(assignment) else {
            return;
        };
        let checker = TypeChecker::new(self.context.analysis, knowledge);
        let [Some(types), Some(tables), Some(sequences)] = [
            CoreType::Type,
            CoreType::MutableHashTable,
            CoreType::Sequence,
        ]
        .map(|class| checker.resolve_type_at(&class.object_name(), position, knowledge)) else {
            return;
        };
        let lone = domains.len() == 1;
        let session = InferenceSession::new(&checker, self.context.source, self.snapshot);
        let evaluator = session.evaluator();
        for domain in domains {
            self.required_value(domain, "installation domain", knowledge);
            let class = evaluator.knowledge(domain);
            if class.denoted_type.is_some()
                || lone && class.is_within(&sequences) == Some(true)
                || domain
                    .unparenthesized()
                    .is_some_and(|name| self.reported_unresolved(name))
            {
                continue;
            }
            let label = class.inferred_type.label().unwrap_or_default();
            match (class.is_within(&types), class.is_within(&tables)) {
                (_, Some(false)) => self.spawn(
                    &catalog::INSTALL_DOMAIN_REFUSED,
                    domain,
                    format!(
                        "Macaulay2 cannot install a method on a value of class `{label}`: it \
                         records the method in each domain, which must be a mutable hash table, \
                         and refuses this one when the line runs. Install it for a type, such as \
                         the class `{label}`."
                    ),
                ),
                (Some(false), Some(true)) => self.spawn(
                    &catalog::INSTALL_NO_EFFECT,
                    domain,
                    format!(
                        "Installing on a value of class `{label}`, which is no type, has no \
                         effect: a call looks for methods in the class of each argument, and no \
                         value has this table as its class. Install it for a type, made with \
                         `new Type of …`."
                    ),
                ),
                _ => {}
            }
        }
    }
}
