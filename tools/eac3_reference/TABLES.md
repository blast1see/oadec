# Numerical comparison with A/52:2018

Table identifiers below follow TS 102 366 V1.4.1. Indexing starts at zero.
Each record is one row or one linear address. All fields of a tuple are compared.
Only numerical inputs to the stages are used, including exact group ratios and bin limits.
Frequency annotations and rounded average bit costs are excluded.

| ETSI table | ETSI records | A/52 records | Differences |
|---|---:|---:|---:|
| 6.1 | 5 | 5 | 0 |
| 6.2 | 5 | 5 | 0 |
| 6.3 | 5 | 5 | 0 |
| 6.4 | 4 | 4 | 0 |
| 6.5 | 2 | 2 | 0 |
| 6.6 | 4 | 4 | 0 |
| 6.7 | 4 | 4 | 0 |
| 6.8 | 4 | 4 | 0 |
| 6.9 | 4 | 4 | 0 |
| 6.10 | 8 | 8 | 0 |
| 6.11 | 8 | 8 | 0 |
| 6.12 | 50 | 50 | 0 |
| 6.13 | 256 | 256 | 0 |
| 6.14 | 260 | 256 | 4 |
| 6.15 | 50 | 50 | 0 |
| 6.16 | 64 | 64 | 0 |
| 6.17 | 16 | 16 | 0 |
| 6.18 | 16 | 16 | 0 |
| 6.19 | 3 | 3 | 0 |
| 6.20 | 5 | 5 | 0 |
| 6.21 | 7 | 7 | 0 |
| 6.22 | 11 | 11 | 0 |
| 6.23 | 15 | 15 | 0 |
| 6.25 bins | 4 | 4 | 0 |
| 6.26 bins | 4 | 4 | 0 |
| 6.27 bins | 3 | 3 | 0 |
| 6.28 bins | 2 | 2 | 0 |
| 6.33 | 256 | 256 | 0 |
| E.1.9 | 32 | 32 | 0 |
| E.2.8 | 23 | 23 | 0 |
| E.2.9 | 22 | 23 | 1 |
| 4.10 counts | 4 | 4 | 0 |
| 4.11 | 4 | 4 | 0 |
| 4.12 | 8 | 8 | 0 |
| 4.9 | 4 | 4 | 0 |
| E.1.11 | 4 | 4 | 0 |
| 6.24 bins | 18 | 18 | 0 |
| E.1.10 | 17 | 17 | 0 |
| E.1.12 | 17 | 17 | 0 |
| E.2.11 | 18 | 18 | 0 |
| E.2.12 | 32 | 32 | 0 |

## Differences

- 6.14 at 256 has ETSI 0 and A/52 absent.
- 6.14 at 257 has ETSI 0 and A/52 absent.
- 6.14 at 258 has ETSI 0 and A/52 absent.
- 6.14 at 259 has ETSI 0 and A/52 absent.
- E.2.9 at 22 has ETSI absent and A/52 (22, 253).

Table 6.14 is addressed only through 255. Table E.2.8 supplies the terminal
boundary 253 missing from E.2.9. Neither length difference changes a lookup.
