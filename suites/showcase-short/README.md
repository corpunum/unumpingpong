# showcase-short suite

Golden reproduction of the `showcase_short` preset of the video-director skill across the models we use
(shorts-recipe-20261206, step 2). Every model gets the same brief and plans ONE Short as a `dry_run`
`v2_plan.json` (no GPU, no media). The referee grades each plan; nothing here renders anything.

## Files

- `suite.json`: preamble (recipe + plan schema), one case `showcase-short-plan`, `extract_json`, `harness_invalid_if`.
- `referee-showcase.mjs`: per-rule verdict `{pass, reasons, rules:{<id>:{pass,reason}}}`. Exit 0 only if all 14 rules pass.
- `models.json`: qwen-flash, luna, inkling, claude-sonnet, agy.
- `adapters/unavailable.mjs`: stub that exits 75 (SKIPPED). The other adapters are reused from `../council-messaging/adapters/`.
- `fixtures/good|bad`: model-free `--dry-fixture` candidates. `bad/<id>.<rule>.json` breaks exactly one rule.
- `test-referee.mjs`: `node test-referee.mjs` (good all pass; bad fail; each rule has a one-rule counter-example).
- `render-table.mjs`: model x rule table to `~/openunum-briefs/shorts-recipe-golden-<date>.md`.

## Rules (14)

The 8 `showcase_short` rules from the brief: `speaking_h3_flex`, `movement_ltx25`, `unum_frame_unum_image_916`,
`morph_on_drop` (a morph shot covers `music.drop_s`), `no_sfx`, `music_new_song`, `no_endframe_lock_on_walk`,
`multi_place_story` (>= 3 places and a morph). Plus the plan-derivable subset of the gold grader
(`grade_against_gold.mjs`): `gold_duration` (62 s +- 1), `gold_fps_24`, `gold_resolution_1080x1920`,
`gold_lip_sync_aligned` (cue vs shot start <= 0.08 s), `gold_huds_subtitles` (>= 4 each), `gold_end_card`.
Not scored, because they need a rendered MP4: aac audio, loudness, size < 30 MB, HTML logos without CSS keyframes,
1 fps SSIM >= 0.72 against the gold master. Hands and eyes per clip are a visual check, also out of scope.

## Running

```
cd suites/showcase-short
upp golden-run suite.json --models models.json --dry-fixture fixtures/good --json   # model-free, all pass
upp golden-run suite.json --models models.json --dry-fixture fixtures/bad --json    # model-free, fails
node test-referee.mjs
# real run (NOT by the builder): one model at a time, local ones only behind a free worker slot
~/UnumOrchestrator/scripts/worker-slot.sh --wait
upp golden-run suite.json --models models.json --model qwen-flash --busy-check '~/UnumOrchestrator/scripts/worker-slot.sh' --worker-timeout 300 --out out
node render-table.mjs out        # writes ~/openunum-briefs/shorts-recipe-golden-<date>.md (or --out FILE)
```

Strict scoring (corpunum-138): `strict_rate` = passed / (passed + failed + harness_invalid) is the headline and gates
`--target`; `coverage` {scored,total} sits next to it; `valid_rate` is informational. A SKIPPED model has no rate.
`harness_invalid_if` ("wrote a tool call as text") classes framework refusals as `harness_invalid`.

## Models and status

| model | route | state |
|---|---|---|
| qwen-flash | `openai-chat.mjs` on :8080 | ready; only behind `worker-slot.sh --wait` + `--busy-check` |
| luna | `luna-worker.mjs`, thinking low | ready; spends owner Codex quota, needs owner OK |
| inkling | `openai-chat.mjs` on :8089 | ready; SKIPPED when the sidecar is down |
| claude-sonnet | `unavailable.mjs` | TODO: no adapter/rig in this repo; stub exits 75 |
| agy (Gemini) | `unavailable.mjs` | TODO: no adapter/rig; needs an Agy preset or headless route |

## TODO

- `NEW_SONGS` in the referee is the list from the brief (Neon Heart and Castle of Light instrumentals, music-wave song1-3);
  swap it for the list the shipped preset exports. Same for the plan schema in the preamble: when the preset lands, feed its
  SKILL.md section through `context_files` and compare with the real `dry_run` output.
- Haiku (stretch) = another stub entry once a Claude route exists.
