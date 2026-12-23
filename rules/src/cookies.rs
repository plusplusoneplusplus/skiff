//! Which hosts and paths a cookie belongs to, and when a page needs approval.

use vstd::prelude::*;

verus! {

/// ASCII lowercase; every other byte is unchanged.
pub open spec fn low(b: u8) -> u8 {
    if 0x41 <= b <= 0x5a { (b + 0x20) as u8 } else { b }
}

pub open spec fn lowered(s: Seq<u8>) -> Seq<u8> {
    s.map_values(|b: u8| low(b))
}

fn lower(b: u8) -> (r: u8)
    ensures
        r == low(b),
{
    if b >= 0x41 && b <= 0x5a { b + 0x20 } else { b }
}

/// `text[at..]` starts with `part`, ignoring ASCII case.
fn holds_at(text: &[u8], at: usize, part: &[u8]) -> (r: bool)
    requires
        at + part.len() <= text.len(),
    ensures
        r == (lowered(text@.subrange(at as int, at + part.len())) == lowered(part@)),
{
    let ghost piece = text@.subrange(at as int, at + part.len());
    let mut i: usize = 0;
    while i < part.len()
        invariant
            i <= part.len(),
            at + part.len() <= text.len(),
            piece == text@.subrange(at as int, at + part.len()),
            forall|j: int| 0 <= j < i ==> low(#[trigger] piece[j]) == low(part@[j]),
        decreases part.len() - i,
    {
        if lower(text[at + i]) != lower(part[i]) {
            assert(lowered(piece)[i as int] != lowered(part@)[i as int]);
            return false;
        }
        i += 1;
    }
    assert(lowered(piece) =~= lowered(part@));
    true
}

/// `host` is `site` itself or one of its subdomains, ignoring ASCII case: whole labels only,
/// so `notexample.com` is not part of `example.com`.
pub open spec fn within(host: Seq<u8>, site: Seq<u8>) -> bool {
    lowered(host) == lowered(site) || exists|sub: Seq<u8>|
        lowered(host) == sub + seq![0x2eu8] + lowered(site)
}

proof fn lemma_within_by_suffix(host: Seq<u8>, site: Seq<u8>)
    ensures
        within(host, site) <==> lowered(host) == lowered(site) || (host.len() > site.len()
            && host[host.len() - site.len() - 1] == 0x2e
            && lowered(host.skip(host.len() - site.len())) == lowered(site)),
{
    let h = lowered(host);
    let n = host.len() - site.len();
    if host.len() > site.len() && host[n - 1] == 0x2e && lowered(host.skip(n)) == lowered(site) {
        let sub = h.take(n - 1);
        assert(lowered(host.skip(n)) =~= h.skip(n));
        assert(h[n - 1] == 0x2e);
        assert(h =~= sub + seq![0x2eu8] + lowered(site));
    }
    if within(host, site) && h != lowered(site) {
        let sub = choose|sub: Seq<u8>| h == sub + seq![0x2eu8] + lowered(site);
        assert(h.len() == host.len() && lowered(site).len() == site.len());
        assert(h[n - 1] == 0x2e);
        assert(h[n - 1] == low(host[n - 1]));
        assert(h.skip(n) =~= lowered(site));
        assert(lowered(host.skip(n)) =~= h.skip(n));
    }
}

fn is_within(host: &[u8], site: &[u8]) -> (r: bool)
    ensures
        r == within(host@, site@),
{
    proof {
        lemma_within_by_suffix(host@, site@);
        assert(lowered(host@).len() == host@.len() && lowered(site@).len() == site@.len());
    }
    if host.len() < site.len() {
        return false;
    }
    let n = host.len() - site.len();
    assert(host@.subrange(n as int, n + site.len()) =~= host@.skip(n as int));
    if !holds_at(host, n, site) {
        assert(n == 0 ==> host@.skip(0) =~= host@);
        return false;
    }
    assert(n == 0 ==> host@.skip(0) =~= host@);
    n == 0 || host[n - 1] == 0x2e
}

/// A stored cookie domain without the leading dot that marks "and subdomains".
pub open spec fn bare(domain: Seq<u8>) -> Seq<u8> {
    if domain.len() > 0 && domain[0] == 0x2e { domain.skip(1) } else { domain }
}

fn strip_dot(domain: &[u8]) -> (r: &[u8])
    ensures
        r@ == bare(domain@),
{
    if domain.len() > 0 && domain[0] == 0x2e {
        let rest = vstd::slice::slice_subrange(domain, 1, domain.len());
        assert(rest@ =~= domain@.skip(1));
        rest
    } else {
        domain
    }
}

/// Whether a cookie of `domain` goes to `host` (RFC 6265 section 5.1.3). A leading dot means the
/// domain and its subdomains; without one the cookie is for that host alone.
pub fn domain_matches(host: &[u8], domain: &[u8]) -> (r: bool)
    ensures
        r == if domain@.len() > 0 && domain@[0] == 0x2e {
            within(host@, bare(domain@))
        } else {
            lowered(host@) == lowered(domain@)
        },
{
    if domain.len() > 0 && domain[0] == 0x2e {
        return is_within(host, strip_dot(domain));
    }
    if host.len() != domain.len() {
        assert(lowered(host@).len() != lowered(domain@).len());
        return false;
    }
    assert(host@.subrange(0, domain.len() as int) =~= host@);
    holds_at(host, 0, domain)
}

/// Whether a cookie of `domain` belongs to `site` or one of its subdomains.
pub fn of_site(site: &[u8], domain: &[u8]) -> (r: bool)
    ensures
        r == within(bare(domain@), site@),
{
    is_within(strip_dot(domain), site)
}

/// RFC 6265 section 5.1.4: the cookie path is the request path, or a prefix of it that ends at a
/// segment boundary.
pub open spec fn path_covers(request: Seq<u8>, path: Seq<u8>) -> bool {
    &&& path.is_prefix_of(request)
    &&& request.len() == path.len() || (path.len() > 0 && path.last() == 0x2f) || request[path.len() as int]
        == 0x2f
}

pub fn path_matches(request: &[u8], path: &[u8]) -> (r: bool)
    ensures
        r == path_covers(request@, path@),
{
    if request.len() < path.len() {
        return false;
    }
    let mut i: usize = 0;
    while i < path.len()
        invariant
            i <= path.len() <= request.len(),
            forall|j: int| 0 <= j < i ==> #[trigger] request@[j] == path@[j],
        decreases path.len() - i,
    {
        if request[i] != path[i] {
            return false;
        }
        i += 1;
    }
    assert(path@ =~= request@.subrange(0, path.len() as int));
    request.len() == path.len() || (path.len() > 0 && path[path.len() - 1] == 0x2f)
        || request[path.len()] == 0x2f
}

/// While a control turn drives the view, a new document must wait for site approval unless
/// it is on the host already shown. `None` is a page with no web host.
pub fn needs_approval(new_document: bool, current: Option<&[u8]>, target: &[u8]) -> (r: bool)
    ensures
        r == (new_document && !(current is Some && lowered(current->0@) == lowered(target@))),
{
    if !new_document {
        return false;
    }
    match current {
        Some(host) => {
            if host.len() != target.len() {
                assert(lowered(host@).len() != lowered(target@).len());
                return true;
            }
            assert(host@.subrange(0, target.len() as int) =~= host@);
            !holds_at(host, 0, target)
        },
        None => true,
    }
}

} // verus!
