//! Finds struct field offsets in the kernel's own type information (BTF).
//!
//! Rust eBPF programs cannot use CO-RE relocations, so the loader looks the
//! offsets up at start and passes them in. Format:
//! <https://docs.kernel.org/bpf/btf.html>

use std::collections::HashMap;

pub const KERNEL_BTF: &str = "/sys/kernel/btf/vmlinux";

const STRUCT: u32 = 4;
const UNION: u32 = 5;

pub struct KernelTypes {
    data: Vec<u8>,
    strings: usize,
    /// Position of each type in `data`. Type 0 is `void` and has no record.
    types: Vec<usize>,
    structs: HashMap<Vec<u8>, Vec<usize>>,
}

impl KernelTypes {
    pub fn parse(data: Vec<u8>) -> Option<Self> {
        if data.get(..2)? != 0xeb9f_u16.to_le_bytes() {
            return None;
        }
        let mut btf = Self {
            data,
            strings: 0,
            types: vec![0],
            structs: HashMap::new(),
        };
        let header = btf.word(4)? as usize;
        let mut at = header + btf.word(8)? as usize;
        let end = at + btf.word(12)? as usize;
        btf.strings = header + btf.word(16)? as usize;
        while at < end {
            let info = btf.word(at + 4)?;
            let (kind, members) = ((info >> 24) & 0x1f, (info & 0xffff) as usize);
            let id = btf.types.len();
            btf.types.push(at);
            if kind == STRUCT {
                let name = btf.string(btf.word(at)?)?.to_vec();
                btf.structs.entry(name).or_default().push(id);
            }
            at += 12
                + match kind {
                    1 | 14 | 17 => 4,                         // int, var, decl_tag
                    3 => 12,                                  // array
                    STRUCT | UNION | 15 | 19 => 12 * members, // and datasec, enum64
                    6 | 13 => 8 * members,                    // enum, func_proto
                    2 | 7..=12 | 16 | 18 => 0,                // pointers, typedefs and the like
                    _ => return None,
                };
        }
        Some(btf)
    }

    /// Byte offset of `field` in `struct name`, looking through anonymous members.
    pub fn offset(&self, name: &str, field: &str) -> Option<u32> {
        let ids = self.structs.get(name.as_bytes())?;
        let bits = ids
            .iter()
            .find_map(|id| self.member(*id, field.as_bytes()))?;
        (bits % 8 == 0).then_some(bits / 8)
    }

    fn member(&self, id: usize, field: &[u8]) -> Option<u32> {
        let at = *self.types.get(id)?;
        let info = self.word(at + 4)?;
        if !matches!((info >> 24) & 0x1f, STRUCT | UNION) {
            return None;
        }
        let has_bitfields = info >> 31 == 1;
        for i in 0..(info & 0xffff) as usize {
            let member = at + 12 + 12 * i;
            let name = self.string(self.word(member)?)?;
            let mut bits = self.word(member + 8)?;
            if has_bitfields {
                bits &= 0x00ff_ffff;
            }
            if name == field {
                return Some(bits);
            }
            if name.is_empty()
                && let Some(inner) = self.member(self.word(member + 4)? as usize, field)
            {
                return Some(bits + inner);
            }
        }
        None
    }

    fn word(&self, at: usize) -> Option<u32> {
        let bytes = self.data.get(at..at + 4)?;
        Some(u32::from_le_bytes(bytes.try_into().ok()?))
    }

    fn string(&self, offset: u32) -> Option<&[u8]> {
        let tail = self.data.get(self.strings + offset as usize..)?;
        tail.split(|b| *b == 0).next()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_every_field_the_program_needs_in_this_kernel() {
        let types = KernelTypes::parse(std::fs::read(KERNEL_BTF).unwrap()).unwrap();
        for (global, name, field) in crate::OFFSETS {
            let offset = types.offset(name, field);
            println!("{global:<18} {name}.{field} = {offset:?}");
            assert!(offset.is_some(), "{name}.{field}");
        }
        // Stable, simple layouts, as a check on the parser itself.
        assert_eq!(types.offset("path", "dentry"), Some(8));
        assert_eq!(types.offset("list_head", "prev"), Some(8));
        assert_eq!(types.offset("qstr", "name"), Some(8));
        assert_eq!(types.offset("path", "missing"), None);
    }

    #[test]
    fn rejects_data_that_is_not_btf() {
        assert!(KernelTypes::parse(Vec::new()).is_none());
        assert!(KernelTypes::parse(vec![0; 64]).is_none());
    }
}
