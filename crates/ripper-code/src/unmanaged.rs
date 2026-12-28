//! IL2CPP does not store which type parameters have the constraint `unmanaged`. It is needed by everything that has a
//! pointer to a value of such a type, and by the type parameters which are given to these.

use std::collections::HashSet;

use crate::model::*;

/// The number of a type parameter in its type or method
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Parameter {
    Type(TypeId, u16),
    Method(TypeId, u32, u16),
}

struct Search<'a> {
    code: &'a Code,
    found: HashSet<Parameter>,
    /// Where the types are which are looked at
    owner: TypeId,
    method: Option<u32>,
}

impl Search<'_> {
    fn add(&mut self, of: &Type) {
        match of {
            Type::TypeParameter(index) => drop(self.found.insert(Parameter::Type(self.owner, *index))),
            Type::MethodParameter(index) => {
                if let Some(method) = self.method {
                    self.found.insert(Parameter::Method(self.owner, method, *index));
                }
            }
            Type::Generic(generic) => generic.1.iter().for_each(|argument| self.add(argument)),
            Type::Pointer(inner) => self.add(inner),
            _ => {}
        }
    }

    fn look(&mut self, of: &Type) {
        match of {
            Type::Pointer(inner) => {
                self.add(inner);
                self.look(inner);
            }
            Type::Array(inner) | Type::Matrix(inner, _) | Type::Reference(inner) => self.look(inner),
            Type::Generic(generic) => {
                let id = self.code.definition(&generic.0);
                for (index, argument) in generic.1.iter().enumerate() {
                    if id.is_some_and(|id| self.found.contains(&Parameter::Type(id, index as u16))) {
                        self.add(argument);
                    }
                    self.look(argument);
                }
            }
            _ => {}
        }
    }

    fn look_at_type(&mut self, id: TypeId) {
        let definition = self.code.get(id);
        (self.owner, self.method) = (id, None);
        definition.fields.iter().for_each(|f| self.look(&f.field_type));
        definition.parent.iter().chain(&definition.interfaces).for_each(|t| self.look(t));
        definition.generic_parameters.iter().flat_map(|p| &p.constraints).for_each(|t| self.look(t));
        for (index, method) in definition.methods.iter().enumerate() {
            self.method = Some(index as u32);
            self.look(&method.return_type);
            method.parameters.iter().for_each(|p| self.look(&p.parameter_type));
            method.generic_parameters.iter().flat_map(|p| &p.constraints).for_each(|t| self.look(t));
        }
        // Types in others have the same type parameters.
        for &nested in &definition.nested {
            let count = definition.generic_parameters.len().min(self.code.get(nested).generic_parameters.len());
            for index in 0..count as u16 {
                let (outer, inner) = (Parameter::Type(id, index), Parameter::Type(nested, index));
                if self.found.contains(&outer) || self.found.contains(&inner) {
                    self.found.extend([outer, inner]);
                }
            }
        }
    }
}

/// Marks the type parameters which need the constraint.
pub fn mark(code: &mut Code) {
    let has_parameters = |t: &TypeDef| !t.generic_parameters.is_empty() || t.methods.iter().any(|m| !m.generic_parameters.is_empty());
    let types: Vec<TypeId> = (0..code.types.len() as TypeId).filter(|id| has_parameters(code.get(*id))).collect();
    let mut search = Search { code, found: HashSet::new(), owner: 0, method: None };
    loop {
        let count = search.found.len();
        types.iter().for_each(|id| search.look_at_type(*id));
        if search.found.len() == count {
            break;
        }
    }
    for parameter in search.found {
        let parameters = match parameter {
            Parameter::Type(id, index) => (&mut code.types[id as usize].generic_parameters, index),
            Parameter::Method(id, method, index) => (&mut code.types[id as usize].methods[method as usize].generic_parameters, index),
        };
        if let Some(found) = parameters.0.get_mut(usize::from(parameters.1)) {
            found.flags |= generic_flags::UNMANAGED;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn pointers_need_unmanaged_types() {
        let parameter = || vec![GenericParameter { name: "T".into(), ..Default::default() }];
        let mut code = Code::default();
        let pointer = Type::Pointer(Arc::new(Type::TypeParameter(0)));
        let field = |field_type: Type| Field {
            name: "a".into(),
            flags: 0,
            field_type,
            is_volatile: false,
            constant: None,
            offset: None,
            attributes: Vec::new(),
        };
        let with = |fields: Vec<Field>| TypeDef { generic_parameters: parameter(), fields, ..Default::default() };
        code.types.push(with(vec![field(pointer)]));
        // A type which uses the first one, and one which does not
        code.types.push(with(vec![field(Type::Generic(Arc::new((Type::Class(0), vec![Type::TypeParameter(0)]))))]));
        code.types.push(with(vec![field(Type::TypeParameter(0))]));
        mark(&mut code);
        let is_marked = |id: usize| code.types[id].generic_parameters[0].flags & generic_flags::UNMANAGED != 0;
        assert_eq!([is_marked(0), is_marked(1), is_marked(2)], [true, true, false]);
    }
}
