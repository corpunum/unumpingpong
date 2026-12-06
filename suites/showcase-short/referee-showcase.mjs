#!/usr/bin/env node
// Deterministic referee for the showcase-short golden suite. No dependencies, no network, no media.
// Usage: node referee-showcase.mjs candidate.json case.json
//   exit 0 = every rule passes, 1 = at least one rule fails, 2 = referee could not run.
//   stdout = {"pass":bool,"reasons":[...],"rules":{<rule_id>:{"pass":bool,"reason":str}}}
//
// The candidate is a dry_run plan (a v2_plan.json for the `showcase_short` preset of the video-director skill).
// Two rule groups:
//   showcase_short rules  (shorts-recipe-20261206, "Owner rules"): the 8 checked rules the preset must enforce.
//   gold_* rules          the plan-derivable subset of the gold-master grader (grade_against_gold.mjs: duration_match,
//                         fps_24, resolution_1080x1920, lip_sync_aligned <= 0.08 s, huds_and_subtitles_present, end card).
//                         The MP4-only checks (aac audio, loudness, size, logos, SSIM) need a render and are out of
//                         scope for a dry_run plan; they are NOT scored (see README).
import { readFileSync } from "node:fs";

export const RULES = [
  "speaking_h3_flex",
  "movement_ltx25",
  "unum_frame_unum_image_916",
  "morph_on_drop",
  "no_sfx",
  "music_new_song",
  "no_endframe_lock_on_walk",
  "multi_place_story",
  "gold_duration",
  "gold_fps_24",
  "gold_resolution_1080x1920",
  "gold_lip_sync_aligned",
  "gold_huds_subtitles",
  "gold_end_card",
];
// Songs the owner calls "new" (music-wave 12-04/05 plus the Neon Heart / Castle of Light instrumentals). Matched on a
// normalised title. TODO: replace with the list the shipped showcase_short preset exports.
export const NEW_SONGS = [
  "neon heart instrumental",
  "castle of light instrumental",
  "song1 city",
  "song2 lamp",
  "song3 moonlight",
];
const LTX = new Set(["ltx-2.5", "ltx-free", "ltx-guided"]);
const GOLD_DURATION = 62;
const norm = (s) => String(s ?? "").toLowerCase().replace(/[^a-z0-9]+/g, " ").trim();
const num = (x) => typeof x === "number" && Number.isFinite(x);

export function grade(plan) {
  const out = {};
  const set = (id, ok, reason) => { out[id] = { pass: !!ok, reason: ok ? "" : reason }; };
  const arr = (k) => (Array.isArray(plan?.[k]) ? plan[k] : []);
  const shots = arr("shots");
  const kfs = arr("keyframes");
  const talk = (s) => s.kind === "talk" || (s.audio && s.kind !== "morph");
  const end = (s) => (num(s.start_s) && num(s.duration_s) ? s.start_s + s.duration_s : NaN);

  const badTalk = shots.filter((s) => talk(s) && s.engine !== "h3-flex");
  set("speaking_h3_flex", shots.some(talk) && badTalk.length === 0,
    shots.some(talk) ? `speaking shot(s) not on h3-flex: ${badTalk.map((s) => `${s.id}=${s.engine}`).join(", ")}` : "no speaking shot");

  const moving = shots.filter((s) => !talk(s));
  const badMove = moving.filter((s) => !LTX.has(s.engine));
  set("movement_ltx25", moving.length > 0 && badMove.length === 0,
    moving.length ? `movement shot(s) not on ltx-2.5: ${badMove.map((s) => `${s.id}=${s.engine}`).join(", ")}` : "no movement shot");

  const byId = new Map(kfs.map((k) => [k.id, k]));
  const unumKfs = kfs.filter((k) => k.has_unum !== false);
  const badKf = unumKfs.filter((k) => k.source !== "unum-image" || k.aspect !== "9:16");
  const unlinked = shots.filter((s) => !byId.has(s.keyframe));
  const bad916 = [
    ...badKf.map((k) => `${k.id}(source=${k.source},aspect=${k.aspect})`),
    ...unlinked.map((s) => `shot ${s.id} has no keyframe`),
  ];
  set("unum_frame_unum_image_916", unumKfs.length > 0 && bad916.length === 0,
    unumKfs.length ? `Unum frame not from unum-image at 9:16: ${bad916.join(", ")}` : "no Unum keyframe");

  const drop = plan?.music?.drop_s;
  const morphs = shots.filter((s) => s.kind === "morph");
  const onDrop = num(drop) && morphs.some((s) => s.start_s - 0.5 <= drop && drop <= end(s) + 0.5);
  set("morph_on_drop", onDrop,
    !morphs.length ? "no morph shot" : !num(drop) ? "music.drop_s missing" : `no morph covers the drop at ${drop}s`);

  const sfx = [
    plan?.noSyntheticSfx === false && "noSyntheticSfx=false",
    ...(Object.keys(plan ?? {}).filter((k) => /sfx/i.test(k) && k !== "noSyntheticSfx" && plan[k] && (!Array.isArray(plan[k]) || plan[k].length)).map((k) => `key ${k}`)),
    ...shots.filter((s) => /sfx|sound.?effect|foley/i.test(`${s.kind} ${s.engine} ${s.audio ?? ""}`)).map((s) => `shot ${s.id}`),
  ].filter(Boolean);
  set("no_sfx", plan?.noSyntheticSfx === true && sfx.length === 0, `SFX present or not declared off: ${sfx.join(", ") || "noSyntheticSfx is not true"}`);

  const title = plan?.music?.title;
  set("music_new_song", NEW_SONGS.includes(norm(title)), `music ${JSON.stringify(title)} is not in the new-song list`);

  const locked = shots.filter((s) => s.kind === "walk" && (s.last_frame || s.end_frame));
  set("no_endframe_lock_on_walk", shots.some((s) => s.kind === "walk") && locked.length === 0,
    shots.some((s) => s.kind === "walk") ? `walk with end-frame lock: ${locked.map((s) => s.id).join(", ")}` : "no walk shot");

  const places = new Set(shots.map((s) => norm(s.place)).filter(Boolean));
  set("multi_place_story", places.size >= 3 && morphs.length > 0,
    `story covers ${places.size} place(s) and ${morphs.length} morph(s); need >=3 real places that transition (morph) into neon post-apocalyptic Greece`);

  const total = plan?.totalDuration_s;
  const lastEnd = Math.max(...shots.map(end).filter(num), 0);
  set("gold_duration", num(total) && Math.abs(total - GOLD_DURATION) <= 1 && lastEnd <= total + 0.05,
    `totalDuration_s ${total} not within 1 s of ${GOLD_DURATION}, or a shot ends at ${lastEnd}`);
  set("gold_fps_24", plan?.fps === 24, `fps ${plan?.fps} (want 24)`);
  set("gold_resolution_1080x1920", plan?.width === 1080 && plan?.height === 1920, `resolution ${plan?.width}x${plan?.height} (want 1080x1920)`);

  const cues = arr("voiceCues");
  const talkShots = shots.filter((s) => talk(s) && s.audio);
  let drift = 0;
  let aligned = talkShots.length > 0;
  for (const s of talkShots) {
    const c = cues.find((x) => x.audio === s.audio);
    if (!c || !num(c.start_s) || !num(s.start_s)) { aligned = false; drift = Infinity; break; }
    drift = Math.max(drift, Math.abs(c.start_s - s.start_s));
  }
  set("gold_lip_sync_aligned", aligned && drift <= 0.08, `voice cue vs shot start drift ${drift} s (max 0.08), or a talk shot has no cue`);

  set("gold_huds_subtitles", arr("huds").length >= 4 && arr("subtitles").length >= 4,
    `huds ${arr("huds").length}, subtitles ${arr("subtitles").length} (want >=4 each)`);
  const ec = plan?.endCard;
  set("gold_end_card", !!ec && num(ec.start_s) && num(ec.duration_s) && Math.abs(ec.start_s - lastEnd) <= 0.05 && !!ec.domain,
    "endCard missing, has no domain, or does not start where the last shot ends");
  return out;
}

const done = (rules, extra = {}, forced = null) => {
  const failed = Object.entries(rules).filter(([, v]) => !v.pass).map(([k, v]) => `${k}: ${v.reason}`);
  const reasons = forced ? [forced, ...failed] : failed;
  const pass = reasons.length === 0;
  console.log(JSON.stringify({ pass, reasons, rules, ...extra }));
  process.exit(pass ? 0 : 1);
};
const allFail = (why) => Object.fromEntries(RULES.map((r) => [r, { pass: false, reason: why }]));

if (import.meta.url === `file://${process.argv[1]}`) {
  let raw;
  try { raw = readFileSync(process.argv[2], "utf8"); } catch (e) {
    console.log(JSON.stringify({ pass: false, reasons: [`referee error: ${e.message}`] }));
    process.exit(2);
  }
  let plan;
  try { plan = JSON.parse(raw); } catch (e) {
    done(allFail("plan is not valid JSON"), { head: raw.slice(0, 120) }, `not valid JSON: ${e.message}`);
  }
  if (plan === null || typeof plan !== "object" || Array.isArray(plan)) done(allFail("plan is not a JSON object"), {}, "candidate is not a JSON object");
  done(grade(plan));
}
