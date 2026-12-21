use syn::{Ident, Type};

/// Options supplied to `#[tool]`.
#[derive(Default)]
pub(super) struct ToolAttributes {
    pub(super) name: Option<String>,
    pub(super) description: Option<String>,
    pub(super) return_direct: bool,
    pub(super) annotations: Annotations,
}

/// Defaults match the conservative runtime ToolAnnotations defaults.
pub(super) struct Annotations {
    pub(super) read_only: bool,
    pub(super) destructive: bool,
    pub(super) idempotent: bool,
    pub(super) open_world: bool,
}

impl Default for Annotations {
    fn default() -> Self {
        Self {
            read_only: false,
            destructive: true,
            idempotent: false,
            open_world: true,
        }
    }
}

/// One function argument shared by schema generation and runtime decoding.
pub(super) struct Param {
    pub(super) name: Ident,
    pub(super) ty: Type,
    pub(super) description: Option<String>,
    pub(super) required: Option<bool>,
}
