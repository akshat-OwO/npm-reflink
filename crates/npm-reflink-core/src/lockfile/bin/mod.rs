mod field;
mod normalize;

pub(super) use self::field::deserialize_present_bin;
pub use self::{
    field::BinField,
    normalize::{BinNormalization, classify_bin_field, normalize_bin_field},
};
