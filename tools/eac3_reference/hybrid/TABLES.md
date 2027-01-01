# Numerical comparison with A/52:2018

Table numbers below follow TS 102 366 V1.4.1. Rows are matched by key.
Counts exclude row keys and include quantizer labels and N/A cells.
The frame strategy mapping comes from the supplied earlier reference.
All 5,736 VQ words are compared as unsigned hex patterns before scaling.

| Table | Rows | Cells |
|---|---:|---:|
| E.1.3 | 4 | 4 |
| E.1.9 | 32 | 192 |
| E.2.1 | 64 | 64 |
| E.2.2 | 20 | 67 |
| E.2.3 | 4 | 20 |
| E.2.4 | 3 | 3 |
| E.2.5 | 12 | 180 |
| E.2.6 | 24 | 144 |
| E.3.1 | 4 | 24 |
| E.3.2 | 8 | 48 |
| E.3.3 | 16 | 96 |
| E.3.4 | 32 | 192 |
| E.3.5 | 128 | 768 |
| E.3.6 | 256 | 1536 |
| E.3.7 | 512 | 3072 |

## Differences

For E.2.5 each row is one value of m from E.2.2. The columns are the five
widths, five level counts and five steps in printed order, numbered from zero.
Column 10 is the G = 1 step. ETSI p. 156 prints 2/(2^m − 1). A/52 p. 183
prints 2/(2m − 1) with a baseline m. The entries below take that typography
literally. The two formulas were checked on rendered pages. The implementation
uses ETSI only. Other rows are extracted from the comparison PDF at run time.

| Table | Row | Column | ETSI | A/52 |
|---|---|---:|---:|---:|
| E.2.5 | 3 | 10 | 2/7 | 2/5 |
| E.2.5 | 4 | 10 | 2/15 | 2/7 |
| E.2.5 | 5 | 10 | 2/31 | 2/9 |
| E.2.5 | 6 | 10 | 2/63 | 2/11 |
| E.2.5 | 7 | 10 | 2/127 | 2/13 |
| E.2.5 | 8 | 10 | 2/255 | 2/15 |
| E.2.5 | 9 | 10 | 2/511 | 2/17 |
| E.2.5 | 10 | 10 | 2/1023 | 2/19 |
| E.2.5 | 11 | 10 | 2/2047 | 2/21 |
| E.2.5 | 12 | 10 | 2/4095 | 2/23 |
| E.2.5 | 14 | 10 | 2/16383 | 2/27 |
| E.2.5 | 16 | 10 | 2/65535 | 2/31 |
