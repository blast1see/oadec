# AC-3 and E-AC-3 fixtures: a dependent substream, and coupling

Twelve short streams of generated signals, for what the authored scene under
`crates/oadec-cli/tests/fixtures` does not carry: a programme of more than 5.1
channels, with coupling and without, a stereo programme, AC-3, a 5.1.2 JOC stream with an AC-3 core
and height channels, the carrier of the JOC downmix configuration 2 and 4
tests, one signal at three sampling frequencies, two cores of 5.0 and 3.0, and one of 3/1. Nothing here is taken from a title.

They stand in a folder of their own because the tests of the command line walk
every stream under their fixtures and hold the list to what it was.

| File | Bytes | SHA-256 | What it is |
|---|---:|---|---|
| `eac3-71-tones.ec3` | 163 840 | `d0d9ed8aba5f72bbc4205f7f385ae1c762b276f89411b123196e69b6838fc91b` | 40 frame groups of a 7.1 programme: an independent substream (`acmod 7` and LFE) and a dependent one (`acmod 5`, `chanmap 0x1a00`: Ls, Rs and the rear pair). Dolby Encoding Engine 5.2.1, `pcm_to_ddp` with `encoder_mode=ddp71` at 1024 kbit/s, from one sine a channel at -20 dBFS: L 400 Hz, R 630 Hz, C 1000 Hz, LFE 55 Hz, Ls 1600 Hz, Rs 2500 Hz, Lrs 4000 Hz, Rrs 6300 Hz. The first 40 groups of that encode, cut at a frame boundary. No coupling |
| `eac3-71-coupled.ec3` | 61 440 | `df3d6c5535f25b9f68b739cf5ed9fd1dc3b67c52857fec496932c7d197dade6f` | 40 frame groups of a 7.1 programme coupled in both substreams: the independent (`acmod 7` and LFE) from bin 61 and the dependent (`acmod 5`, `chanmap 0x1a00`) from bin 37, to bin 109 in every block, with spectral extension above. Dolby Encoding Engine 5.2.1, `pcm_to_ddp` with `encoder_mode=ddp71` at 384 kbit/s, loudness measured and not corrected, from four seconds of generated noise: one noise shared by the eight channels at gains that move slowly, and a noise of each channel's own, at about -24 dBFS, the LFE low-passed at 120 Hz (seed 20261206). Groups 8 to 47 of that encode, cut with `tools/ec3_cut.py`. The carrier of the 7.1 test of `decode --decorrelate` |
| `eac3-51-hybrid-coupled.ec3` | 18 432 | `5b58062dcf8057b3c2949230ad9d2968a250300ec4b69197e3399596ea858941` | 12 frames of a 5.1 programme whose coupling channel is coded with the adaptive hybrid transform in 11 of them and has coefficients without bits there, which no other fixture does: every frame but one decodes to other samples throughout with `--aht-coupling-fill dolby` than with `none`. Dolby Encoding Engine 6.5.4, `dee_ddp_encoder -e ddp -c 5.1 --data-rate 384 --loudness-management measure_only`, from 24 seconds of a generated signal: chords of five harmonic voices with partials to 14 kHz under a pulse of 120 a minute, and band-limited noise, part of it shared by the channels, peak -8 dBFS (seed 20261210). Frames 8 to 19 of that encode, cut with `tools/ec3_cut.py`. The carrier of the tests of the default of `--aht-coupling-fill` |
| `joc-512-tones.ec3` | 110 592 | `250c8102e6b008f7062903e887f765be4082b174a3996f0974a3d49792375500` | 24 frame groups of a 5.1.2 JOC stream: an AC-3 core (`acmod 7` and LFE) and an E-AC-3 dependent substream (`acmod 5`, `chanmap 0xa010`: L, R, Vhl, Vhr), JOC downmix configuration 4, 15 objects. Authored with `oadec atmos-author` from a scene of seven static objects, one sine each at -20 dBFS, at (-1, 1, 0) 400 Hz, (1, 1, 0) 630 Hz, (0, 1, 0) 1000 Hz, (-1, -1, 0) 1600 Hz, (1, -1, 0) 2500 Hz, (-1, 1, 1) 4000 Hz and (1, 1, 1) 6300 Hz, and a 55 Hz LFE bed at -20 dBFS, 96 000 samples; encoded by `dee_ddpjoc_encoder` of the Dolby Encoding Engine 5.7.2 with `--encoder bluray --data-rate 1152 --start 0`, and groups 8 to 31 cut out with `tools/ec3_cut.py`. Each core channel carries its own tone, the others at least 90 dB under it: L 400, R 630, C 1000, LFE 55, Ls 1600, Rs 2500, Vhl 4000, Vhr 6300 Hz. The carrier of the configuration 2 and 4 tests of `oadec-engine/tests/joc_configs.rs` |
| `eac3-20-coupled.ec3` | 32 256 | `c4f71d7449f59e6b39cd4c3819702cd8501bc4ff5276546db5d6cf452150bdef` | 63 frames of stereo E-AC-3 at 128 kbit/s that uses coupling and rematrixing. FFmpeg's `eac3` encoder (`ffmpeg version 2026-11-19-git-01ca75d350`, `-b:a 128k -bitexact`) |
| `ac3-20-coupled.ac3` | 32 256 | `505220dbe220dbdc31eba77440ebc173f2719e47a33e5a31e6eb47ea897729a9` | the same signal as AC-3: FFmpeg's `ac3` encoder, `-b:a 128k -bitexact`. Coupling and rematrixing |
| `eac3-20-48000.ec3` | 3 072 | `d56d404196540e3f431290532799144cf48955b9c3cd78e1ee390a793e5e3c00` | 8 frames of stereo E-AC-3 at 48 kHz, sines of 1000 and 1500 Hz. FFmpeg's `eac3` encoder (`ffmpeg version 2026-12-24-git-2e805fa820`, `-b:a 96k -bitexact`), as the three below. Laid end to end, the three rates are the streams of `crates/oadec-cli/tests/cli_rate_change.rs` |
| `eac3-20-44100.ec3` | 3 342 | `c300517d97b1739646e7e3012fde33d4fd1444a4e66cc1c382e3fa8741e57015` | the same at 44.1 kHz, sines of 1300 and 1800 Hz |
| `eac3-20-32000.ec3` | 4 608 | `d398b3f0ea6fa746bcc5ac49d1c3f2bf2bc08f8b6b9405d8b440b8176c54ebe6` | the same at 32 kHz, sines of 1600 and 2100 Hz |
| `eac3-50.ec3` | 6 144 | `a1a9756e3d049d079f0ca90c5f9229174a10b6ee1ef5949b6be7b688d452339e` | 8 frames of 5.0 (`acmod 7`) at 48 kHz and 192 kbit/s: L 400 Hz, R 700 Hz, C 1100 Hz, Ls 1700 Hz, Rs 2300 Hz |
| `eac3-30.ec3` | 4 096 | `c1962f44a0dd0ac27b9acfcffc3c383606ad60731170d6af0ea6465780d47467` | 8 frames of 3.0 (`acmod 3`) at 48 kHz and 128 kbit/s: L, R and C of the stream above. In front of the dependent substream of `eac3-71-tones.ec3`, which carries Ls and Rs too, either core makes a programme of the same seven channels |
| `eac3-31.ec3` | 4 096 | `6114fb1764b7c8aeb93b389b506f5a3470fcb412f760d949ed6f783d95a93db7` | 8 frames of 3/1 (`acmod 5`) at 48 kHz and 128 kbit/s: L 400 Hz, R 700 Hz, C 1100 Hz, S 1700 Hz. A part whose one surround has no place among the channels of a 5.1 object programme |

Four of the six streams of round 19; the other two are the first at their own rate and tones:

```
ffmpeg -f lavfi -i "sine=frequency=1000:sample_rate=48000" -f lavfi -i "sine=frequency=1500:sample_rate=48000" -filter_complex "[0][1]join=inputs=2:channel_layout=stereo,atrim=end_sample=12032" -c:a eac3 -b:a 96k -bitexact -f eac3 eac3-20-48000.ec3
ffmpeg -f lavfi -i "aevalsrc=0.1*sin(2*PI*400*t)|0.1*sin(2*PI*700*t)|0.1*sin(2*PI*1100*t):s=48000:c=3.0" -af atrim=end_sample=12032 -c:a eac3 -b:a 128k -bitexact -f eac3 eac3-30.ec3
ffmpeg -f lavfi -i "aevalsrc=0.1*sin(2*PI*400*t)|0.1*sin(2*PI*700*t)|0.1*sin(2*PI*1100*t)|0.1*sin(2*PI*1700*t)|0.1*sin(2*PI*2300*t):s=48000:c=5.0(side)" -af atrim=end_sample=12032 -c:a eac3 -b:a 192k -bitexact -f eac3 eac3-50.ec3
ffmpeg -f lavfi -i "aevalsrc=0.1*sin(2*PI*400*t)|0.1*sin(2*PI*700*t)|0.1*sin(2*PI*1100*t)|0.1*sin(2*PI*1700*t):s=48000:c=4.0" -af atrim=end_sample=12032 -c:a eac3 -b:a 128k -bitexact -f eac3 eac3-31.ec3
```

The stereo signal of the two coupled streams is two seconds at 48 kHz, 24 bits: a band of noise the two
channels share above 5 kHz, noise of each channel's own between 1 and 4.5 kHz,
and a tone of 440 Hz in both. The noise comes from FFmpeg's `anoisesrc` with
its seed given, so the signal is the same on every run:

```
ffmpeg -filter_complex "anoisesrc=d=2:c=white:r=48000:a=0.1:seed=1,highpass=f=5000:p=2,asplit=2[s1][s2];anoisesrc=d=2:c=white:r=48000:a=0.06:seed=2,highpass=f=1000:p=2,lowpass=f=4500:p=2[l];anoisesrc=d=2:c=white:r=48000:a=0.06:seed=3,highpass=f=1000:p=2,lowpass=f=4500:p=2[r];sine=f=440:d=2:r=48000,volume=0.3,asplit=2[t1][t2];[s1][l][t1]amix=inputs=3:normalize=0[L];[s2][r][t2]amix=inputs=3:normalize=0[R];[L][R]join=inputs=2:channel_layout=stereo[out]" -map "[out]" -c:a pcm_s24le -bitexact src.wav
ffmpeg -i src.wav -c:a eac3 -b:a 128k -bitexact -f eac3 eac3-20-coupled.ec3
ffmpeg -i src.wav -c:a ac3  -b:a 128k -bitexact -f ac3  ac3-20-coupled.ac3
```
