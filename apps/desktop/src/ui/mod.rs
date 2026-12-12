//! Presentation primitives ported from the original `shared/ui` React components
//! (`Controls`, `Card`, `TitledCard`, `Switch`, `Modal`, `FormControls`, `Tabs`, capsules).
pub mod button;
pub mod capsule;
pub mod card;
pub mod form;
pub mod icon;
pub mod modal;
pub mod page;
pub mod pagination;
pub mod select;
pub mod switch;
pub mod tabs;
pub mod toast;

pub use button::Btn;
pub use capsule::{Capsule, CapsuleItem};
pub use card::{card, pill_badge, titled_card};
pub use form::{form_field, text_input};
pub use icon::{brand_icon, icon};
pub use modal::Modal;
pub use page::page_frame;
pub use pagination::{Pagination, paginate_bounds};
pub use select::{
    MultiSelect, Select, SelectOption, build_model_select_options, resolve_model_label,
};
pub use switch::Toggle;
pub use tabs::Tabs;
pub use toast::{Toast, ToastKind, render_toast_overlay};
