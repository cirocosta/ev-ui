# Direct opens during a visibility change

Use this run as a visibility diagnostic. The primary reported a hide and a show 733.213 ms apart during a batch of 32 static secondary windows. Its two surrounding positive presentation stamps were 800.059 ms apart. Forty-four draws reported skipped with no submission, and three nearby primary serials lacked positive timestamps. The primary CSV records a skip bit and omits the primary dropped flag, so it cannot distinguish every missing timestamp from a drop.

The proposed build showed 29 of 32 secondary windows at least once. Opens 13, 14 and 15 received three explicit zero-time presentation receipts each. The primary hid 238.186 ms after open 13, stayed hidden throughout open 14, then showed 248.449 ms before open 15. The three misses occurred close to the visibility transition. The evidence does not establish a common cause. Two synchronous opens took over a refresh, and the longest was 17.765 ms. The interrupted batch is unsuitable for a continuous-visible primary comparison.

The older host reported no hide or show transitions and showed 10 of 32 peers. Both used the signed revisions and identical repeat harness of the paired 12-open aligned traces, with `--native 32 timer --all` instead. The exported records retain local process IDs and absolute host times. Keep the raw files private.

## SHA256

- single-prior-direct.csv `278aa88a71dfa8cd1cb0fe4dee1538732e6780d47ada3e435c9dea72a55cf0fb`
- single-proposed-direct.csv `d3672ee4197f80bf4a46d50113a180abc11f46975bd88881dfa8126b42d042ff`
