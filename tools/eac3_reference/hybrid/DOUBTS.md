# Readings of TS 102 366 V1.4.1

All options below are keyword switches, off by default. Each saved alternative
switches on one option. Some choices affect helper values alone.

## Eligibility and allocation

* E.2.4.2 p. 147 describes the region counts generally as numbers of exponent
  transmissions. The explicit coupling loop counts a block once if either
  cplstre is set or cplexpstr is new. This can exclude a channel whose
  exponents never change. `exponents_only` follows the general description
  and counts just new coupling exponents. In E.1.2.3 p. 117 ncplblks is
  assigned inside the frame-code branch but tested after both branches.
  It denotes the number of blocks using coupling, so the sum is evaluated
  for both. Leaving it uninitialized gives no numerical reading. The loop's
  own comment limits ncplregs to six coupled blocks. Else it is absent.
* E.2.4.3.1 pp. 151–152 reuses 6.2.2 up to the final lookup. The zero-offset
  bypass in 6.2.2.1 p. 57 gives zero pointers with no computed mask. For
  the supplied earlier reference's alternative arithmetic see
  `../DOUBTS.md` (6.2.1–6.2.2, pp. 56–60). Its `byte_storage` wraps
  variables to signed bytes, `additive_snr` adds the fine offset after
  shifting, `unconditional_lowcomp` always performs the early low-frequency
  assignment, `zero_next` supplies a zero next band for short FBW and
  `relative_delta` starts delta positions at the first active band. Each
  option here affects both pointer paths through the same earlier arrays.

## Gain information

* E.2.4.2 pp. 148–151 sets endbap to 12 for mode 0 as well as mode 1.
  The literal loop marks 8–11 with +1 and increments the active count. The
  switch still sets the section count to zero. E.1.2.4 pp. 124–125 and
  Table E.2.3 p. 155 transmit no gain in mode 0. `inactive_mode0` gives
  every scalar bin the no-gain marker −1 in this mode. Both readings use
  six scalar words for each nonzero flag, including −1. The LFE sum on
  p. 150 includes negative markers but is unused by the printed switch.
* E.1.3.3.27–34 p. 144 and E.2.4.2 p. 151 speak of gains for individual
  mantissas or exponents. The loops count bins and E.2.4.4.2 pp. 154–155
  specifies one gain per six-element DCT block. Reading six gains per bin
  would exceed the explicit field count. A final partial triplet occupies
  five bits. Its leading digits are assigned in increasing frequency order.
  Remaining digits are exposed as padding with no required value.
* E.2.4.4.2 p. 155 gives base-three divisions but maps only 0–2. For
  composite words 27–31 the first digit has no gain. Keep the word, mark
  that gain null and decode the two other digits. `reject_triplet` marks
  all three gains null. Both read all sections. Unlike an unused scalar
  code, an unknown gain leaves the next code length indeterminate. The
  frame trace reports this condition with no invented end position.

## Quantization and transform

* E.2.4.4.1 pp. 153–154 and E.3 pp. 175–191 specify signed 16-bit table
  words without an explicit binary point. Use them as two's-complement
  fractional mantissas in the units of 6.3.3 p. 66 and E.2.4.4.2
  pp. 155–156. `raw_vq` uses the signed integers themselves, multiplying
  these values by 32768.
* E.2.4.4.2 pp. 155–156 and Tables E.2.2 and E.2.5 pp. 153 and 156
  describe a symmetric gain-one quantizer with 2^m − 1 levels, no tag
  and m bits. The full negative symbol is singled out on p. 155. It has
  no symmetric partner, so its raw code is saved with a null value and
  reading continues. `full_negative` applies the signed remap to every
  m-bit pattern, including that one. For gains 2 and 4 the full negative
  small word is always a tag. A full negative large payload is valid.
* E.1.2.4 pp. 124–125, E.1.3.3.29, 32 and 35 p. 144 label each pre-mantissa
  as at most 16 bits. E.2.4.4.2 p. 155 requires additional bits immediately
  after a tag. With Table E.2.5 p. 156 the combined length can reach 20.
  The tag and the following code are separate, each within 16. A combined
  16-bit cap has no specified rule for which bits to remove.
* E.2.4.4.2 p. 156 gives both ideal step sizes in Table E.2.5 and rounded
  coefficients in Table E.2.6. Use the explicit x + ax + b with the
  signed fractional constants exactly as printed. `exact_steps` uses the
  ideal spacings, centered on zero for gain 1. For large codes signed 0
  and −1 start at +1/G and −1/G respectively. Other signed codes extend
  outward in steps. For small codes the fractional value divided by G
  already gives the listed step in both readings.
* Table E.2.2 p. 153 gives zero bits and no quantizer at hebap 0. No AHT
  replacement for 6.3.4 pp. 66–67 is specified. Apply its dither flag to
  the six pre-mantissas, with zero for each disabled flag. `zero_hebap`
  interprets the lack of a quantizer as six zeros, ignoring the supplied
  noise after validation. A separate timing question arises because the
  flags belong to audio blocks (E.1.2.4 p. 118) while E.2.4.5 pp. 156–157
  distinguishes index j from block m. `dither_after` in transform treats
  the supplied zero-bin values as block-domain replacements just before
  exponent scaling, bypassing the inverse DCT for this bin alone. No
  common coupling dither is inserted. 6.3.4 puts that noise after separation.

## Frame order

* E.1.2.4 pp. 124–125 indexes the coupling payload from zero while
  E.2.4.2 p. 148 indexes flags from cplstrtmant. Payload offset zero
  means the first transmitted coupling bin. A literal lookup at absolute
  bin zero would address an uninitialized flag. The returned bin numbers
  include the supplied first bin.
* 6.3.5 p. 68 carries partial groups across exponent sets and pads at
  block end. E.1.2.4 pp. 124–125 introduces no group action at an AHT
  payload. Hold all three ordinary queues over that payload and over
  already-read slots. `reset_at_aht` treats entry into separate AHT
  coding as ending those groups, discarding tails at each actual AHT
  payload. The following ordinary channel can then consume new words.
  The inherited `reject_group` marks all digits of an out-of-range
  ordinary composite null instead of retaining independently defined
  digits (6.3.5 p. 68, error list p. 89).
