//! Splitting DER, the encoding of X.509 certificates, which come from the network.

use vstd::prelude::*;
use vstd::slice::slice_subrange;

verus! {

/// Big-endian number.
pub open spec fn number(bytes: Seq<u8>) -> nat
    decreases bytes.len(),
{
    if bytes.len() == 0 { 0 } else { number(bytes.drop_last()) * 256 + bytes.last() as nat }
}

/// Bytes of header and of contents of the element `input` starts with, before checking that
/// the contents are all there. Lengths use at most four bytes; the indefinite form is refused.
pub open spec fn layout(input: Seq<u8>) -> Option<(nat, nat)> {
    if input.len() < 2 {
        None
    } else if input[1] < 0x80 {
        Some((2, input[1] as nat))
    } else {
        let count = input[1] - 0x80;
        if count == 0 || count > 4 || input.len() < 2 + count {
            None
        } else {
            Some(((2 + count) as nat, number(input.subrange(2, 2 + count))))
        }
    }
}

/// `input` starts with a complete element of this tag.
pub open spec fn fits(input: Seq<u8>, tag: u8) -> bool {
    input.len() > 0 && input[0] == tag && match layout(input) {
        Some((header, length)) => header + length <= input.len(),
        None => false,
    }
}

/// Splits one element with the expected tag into (contents, rest). Total: it never overflows
/// or reads past the input, whatever length the input claims.
pub fn element(input: &[u8], tag: u8) -> (r: Option<(&[u8], &[u8])>)
    ensures
        r is Some <==> fits(input@, tag),
        r matches Some((contents, rest)) ==> {
            let (header, length) = layout(input@)->0;
            &&& contents@ == input@.subrange(header as int, (header + length) as int)
            &&& rest@ == input@.skip((header + length) as int)
            // Parsing the rest always gets closer to the end.
            &&& rest.len() < input.len()
        },
{
    if input.len() < 2 || input[0] != tag {
        return None;
    }
    let first = input[1];
    let mut header: usize = 2;
    let mut length: u64 = first as u64;
    if first >= 0x80 {
        let count = (first - 0x80) as usize;
        if count == 0 || count > 4 || input.len() - 2 < count {
            return None;
        }
        length = 0;
        let ghost all = input@.subrange(2, 2 + count);
        while header < 2 + count
            invariant
                2 <= header <= 2 + count <= input.len(),
                count <= 4,
                all == input@.subrange(2, 2 + count),
                length == number(all.take(header - 2)),
                header == 2 ==> length == 0,
                header == 3 ==> length < 0x100,
                header == 4 ==> length < 0x1_0000,
                header == 5 ==> length < 0x100_0000,
                header == 6 ==> length < 0x1_0000_0000,
            decreases 2 + count - header,
        {
            proof {
                let more = all.take(header - 1);
                assert(more.drop_last() =~= all.take(header - 2));
                assert(more.last() == input@[header as int]);
            }
            length = length * 256 + input[header] as u64;
            header += 1;
        }
        assert(all.take(count as int) =~= all);
    }
    if (input.len() - header) as u64 >= length {
        let end = header + length as usize;
        let contents = slice_subrange(input, header, end);
        let rest = slice_subrange(input, end, input.len());
        assert(rest@ =~= input@.skip(end as int));
        Some((contents, rest))
    } else {
        None
    }
}

} // verus!
