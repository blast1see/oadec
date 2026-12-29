# Readings of TS 102 366 V1.4.1

Options are independent keyword flags. A vector records each single change that affects it.
An error object means that reading cannot produce an admissible answer for that input.

## Exponents

- 6.1.3 pp. 54-55. Step 2 says to subtract the mapping offset but the equation reads
  `dexp = M2`. Use the explicit loop subtracting two from each digit, also in Tables
  6.1-3. `printed_m2` uses the second digit unchanged for all three, often exceeding 24.
- 6.1.3 p. 54. The three coupling count expressions omit operators and all three
  comments say D15. Table 6.4 p. 53, 4.4.3.26 p. 41 and E.2.3.5 p. 146 determine
  the only counts covering the bins once, division by 3, 6 and 12 respectively.
  The partial final FBW group produces extra copies. Only requested bins are returned.
- E.2.3.5 p. 146 and Tables E.2.8-9 p. 158. E.2.9 stops at 21 but E.2.8 gives 253
  explicitly for 22. Use that exclusive endpoint. E.2.3.3 has two consecutive else
  clauses. Inputs supply actual endpoints directly.

## Allocation

- 6.2.1 p. 56 says eight-bit storage but 6.2.2.2 p. 57 expressly requires signed
  13-bit PSD up to 3072, and even the table constants exceed eight bits. Use full
  signed integers with a wide accumulator. `byte_storage` wraps assigned signal
  variables and parameters to signed bytes while keeping the loop indices, addresses,
  literals and expression arithmetic wide. This is diagnostic and loses PSD precision.
  Table 6.10 p. 62 uses signed two's complement, hence 0xf800 is -2048.
- 6.2.2.1 p. 57. In `(coarse - 15) << 4 + fine` C-like precedence adds 4 and
  fine before shifting. This is the default even for very large shifts. `additive_snr`
  shifts four positions, then adds fine, consistent with the 3 and 0.1875 dB steps
  in E.1.3.2.19-20 p. 138. Both shift the result left twice more. The all-zero
  shortcut returns null for stages never executed.
- 6.2.2.3 p. 58. The glyph in the difference is illegible on the rendered page.
  The paragraph specifies the absolute difference, and the branch selects the
  larger operand. Table 6.14 p. 63 prints 260 values but clamps the index at 255.
- 6.2.2.4 pp. 58-59. The semicolon after the first low-compensation test leaves
  a syntactically unmatched else. Use the conditional block as in the next branch.
  `unconditional_lowcomp` executes the 384 assignment unconditionally below 7
  when the function is called. The short FBW range ending at 12 (E.2.8) requests
  an unavailable next band. Hold low compensation as at LFE's last bin by default,
  or use `zero_next` to read a zero-filled next band. At indices 20 and 21 the
  function ignores its next argument.
- 6.2.2.6 p. 60 starts at band zero even in coupling. Skip changes outside the active
  intersection. `relative_delta` takes the first offset relative to the first active
  coupling band per one reading of 4.4.3.51 p. 43. The 50-band expansion limit is
  applied to the coded sequence. The count field is the three-bit value before
  adding one. The zero-count initialization suggested in prose would still iterate
  once, so no delta information uses the explicit disabled state in Table 4.11.
  4.4.3.57 p. 44 points to 4.13, but 4.12 and the loop agree on the eight deltas.

## Mantissas and rematrixing

- 6.3.5 p. 68 and error list p. 89. For an out-of-range composite word, use the
  written divisions and look up each digit independently. The first digit is
  undefined, later digits may be defined. `reject_group` marks all members
  undefined. Both consume exactly one word and identify it as invalid.
- 6.5.4 p. 73, E.2.3.2 pp. 145-146 and 4.4.3.19 p. 40. Use the current band count
  and previously supplied flags by band number on reuse. No initial value for an
  absent flag is specified. Require history for every active band, including flags
  saved by the caller if bandwidth increased. The four-flag observation on p. 73
  applies to ordinary uncoupled channels. The extension explicitly changes the count.

## Transform

- 6.9.4.2 pp. 84-85. Lowercase n appears both as an index and where the surrounding
  text specifies N = 512. Use N for lengths and denominators, n for the sample index.
  `literal_n` reports no result since n < n/8 is false at zero. The inclusive N/2
  in step 1 would give an unused extra input. The deinterleaving reads 0 through 255.
  The short listing also spells the two IFFT inputs and outputs identically. Use
  separate Z and z as explicitly named in step 3 prose, or `short_alias` to zero
  and accumulate in the same arrays (overwriting inputs). Only the former passes
  the independent forward transform identity.
- 6.9.4.1-2 pp. 84-85, 5.2.14 p. 51. PCM format is unspecified. Saturate normalized
  samples to inclusive [-1,1] at step 6. `fractional_limit` makes positive full
  scale the largest binary64 number below 1, like a signed fractional output.
  No output word length or PCM rounding is assumed.


## Standard coupling

- 6.4.1 p. 69 says phase flags represent sub-bands. The syntax in 4.3.3 p. 30
  and E.1.2.4 p. 121 transmits one flag per coupling **band**. By default apply
  that flag throughout the merged band. `phase_per_subband` requires one
  flag per 12 coefficients and rejects the shorter syntax array on a merge.
- E.1.3.3.15 p. 141 and E.1.2.4 p. 120. The default table calls its index
  the coupling sub-band number, but the syntax starts the join array at 1
  relative to the active range. Use that local index as in 4.4.3.13 p. 39.
  `absolute_default` indexes by cplbegf plus local index and may need a
  different number of coordinates. The supplied effective fields are never
  resized to compensate.

## Spectral extension

- E.2.6.4.1 p. 163 indexes the copy-start table directly by spxstrtf.
  Require a nonempty source entirely below the extension. With no source
  the printed equality wrap would copy an uninitialized destination into
  itself. The standard does not give a recovery rule.
- E.2.6.4.2.1-2 p. 164. The blend field is spelled spxblnd in E.1.3.3.10
  and spxblend here. The RMS result uses band where the loop variable is
  bnd. Both refer to the only corresponding field or index.
- E.2.6.4.2.3 p. 165. The initial loops index by an undefined binindex,
  and the wrap loop tests binindex but increments bin. Use the stated
  symmetric 0,1,2,1,0 filter around the extension start and each later
  flagged band start. `literal_notch` reports the undefined index on entry
  instead of executing an indeterminate or nonterminating loop. The phrase
  "all wrap points" could include resets inside very wide bands.
  `internal_notches` adds those centers, which are absent from wrapflag.

