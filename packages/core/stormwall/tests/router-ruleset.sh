#!/bin/sh
# router-ruleset.sh — load the router profile's ruleset and compare the
# listing with jonerix-router.expected, which is what upstream nft 1.1.7
# lists after loading the same file. Then load it again: the file starts
# with `flush ruleset`, so the second load must give the same listing.
#
# Needs root and nf_tables, and flushes the whole ruleset: run it in a
# scratch network namespace. Environment: NFT (default nft), RULES (the
# ruleset), WANT (the expected listing).
DIR=$(cd "$(dirname "$0")" && pwd)
NFT=${NFT:-nft}
RULES=${RULES:-$DIR/../../../../config/profile/router/etc/nftables/jonerix-router.nft}
WANT=${WANT:-$DIR/jonerix-router.expected}
fail=0
"$NFT" -c -f "$RULES" || { echo "FAIL  nft -c -f $RULES"; fail=1; }
for pass in first second; do
    if ! "$NFT" -f "$RULES"; then echo "FAIL  $pass load"; fail=1; continue; fi
    got=$("$NFT" list ruleset)
    if [ "$got" = "$(cat "$WANT")" ]; then echo "ok    $pass load lists as upstream nft does"
    else
        echo "FAIL  $pass load lists differently:"
        printf '%s\n' "$got" | diff "$WANT" - | sed 's/^/      /'
        fail=1
    fi
done
"$NFT" flush ruleset
[ $fail -eq 0 ] && echo "router-ruleset: passed" || echo "router-ruleset: FAILED"
exit $fail
