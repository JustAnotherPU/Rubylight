//! How many nits of an HDR picture an iPhone or iPad shows as its normal white.

/// ITU-R BT.2408's reference white.
pub const DEFAULT_NITS: u32 = 203;
pub const MIN_NITS: u32 = 80;
pub const MAX_NITS: u32 = 300;

/// A stored value within the slider's range.
pub fn clamp(nits: u32) -> u32 {
    nits.clamp(MIN_NITS, MAX_NITS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stored_value_outside_the_range_is_brought_into_it() {
        assert_eq!(clamp(0), MIN_NITS);
        assert_eq!(clamp(DEFAULT_NITS), DEFAULT_NITS);
        assert_eq!(clamp(u32::MAX), MAX_NITS);
    }
}
