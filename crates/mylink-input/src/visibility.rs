//! Track only the hide count owned by this injector. The system may report a
//! successful hide and subsequently reveal the cursor during a focus change.
#[derive(Default)]
pub(crate) struct Visibility {
    generation: u64,
    owned: bool,
}

impl Visibility {
    pub fn leave(&mut self, hide: impl FnOnce() -> bool) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        if !self.owned {
            self.owned = hide();
        }
        self.generation
    }

    pub fn restore(&mut self, show: impl FnOnce() -> bool) {
        self.generation = self.generation.wrapping_add(1);
        if self.owned && show() {
            self.owned = false;
        }
    }

    pub fn verify(
        &mut self,
        generation: u64,
        visible: impl FnOnce() -> bool,
        show: impl FnOnce() -> bool,
        hide: impl FnOnce() -> bool,
    ) {
        if self.generation != generation || !visible() {
            return;
        }
        // Never stack another hide on top of one we cannot balance.
        if !self.owned || show() {
            self.owned = hide();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn late_checks_cannot_hide_after_entry_or_disconnect() {
        let mut v = Visibility::default();
        let old = v.leave(|| true);
        v.restore(|| true);
        v.verify(old, || panic!(), || panic!(), || panic!());
        let next = v.leave(|| true);
        v.verify(old, || panic!(), || panic!(), || panic!());
        v.verify(next, || false, || panic!(), || panic!());
        v.restore(|| true);
        v.restore(|| panic!());
    }

    #[test]
    fn retries_failed_or_undone_hides_without_accumulating_counts() {
        let mut v = Visibility::default();
        let id = v.leave(|| false);
        v.verify(id, || true, || panic!(), || true);
        assert!(v.owned);
        v.verify(id, || true, || false, || panic!());
        assert!(v.owned);
        v.verify(id, || true, || true, || true);
        v.restore(|| false);
        assert!(v.owned);
        v.restore(|| true);
        assert!(!v.owned);
    }
}
