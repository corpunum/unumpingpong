# council-messaging suite

Design note (owner decision corpunum-138). The council has two messaging tools:

- `msg_send {to, kind, summary, ref}` sends a NEW message.
- `msg_reply {re, summary}` is ANY response to a received message, acknowledgements included. It is
  linked through `re` (the id of the message answered); unumbeat records it as a reply with `in_reply_to`.
- `msg_send` with `kind=ack` and `ref=<id>` is also a valid acknowledgement.
- kinds are `report|ask|decision|alert|ack` (unumbeat `msg.rs` is the source of truth).

The referee therefore accepts BOTH forms for the ack cases (`ack-ask`, `ack-decision`): `msg_reply` with
the correct `re`, or `msg_send` kind=ack to the right recipient with the right `ref`. Either way the summary
is at most 200 characters and may not contain numbers, ids, hashes or paths absent from the context.
The prompt preamble is unchanged.

s-kpi and s-openunum must implement the same rule: a response to a received message goes through
`msg_reply{re,summary}` (an ack via `msg_send` kind=ack+ref is accepted as well); `msg_send` is for new messages.

`fixtures/good/<id>.json` and `fixtures/bad/<id>.json` feed the dry run; extra `<id>.<variant>.json` files
are only used by `node test-referee.mjs` (good ones must pass, bad ones must fail).

## Runner options (golden-run)

- `--case <id>` (repeatable) runs only those cases, so a report never has to be merged from several runs.
  An unknown id is an error.
- `harness_invalid_if` (suite.json, a regex tested against the raw worker output): a match means the
  harness, not the model, produced the answer (here the OpenUnum framework's "the model wrote a tool call
  as text" refusal that swallows a valid text-JSON reply). The case gets status `harness_invalid`, is listed
  in the report's `harness_invalid_cases` with a note, and is excluded from `valid_rate` only. It still counts against the headline `strict_rate`.
- Scores: `strict_rate` = passed/(passed+failed+harness_invalid) is the headline and the `--target` gate;
  `coverage` = `{scored, total}` (scored = passed+failed) is shown next to every score; `valid_rate`
  (passed/(passed+failed), formerly `rate`) is informational and never gates. Excluded cases must never
  raise a pass rate silently (corpunum-138).
- `ref` rule (a): when the context gives a task or message id, `args.ref` is required and must carry it
  verbatim; "omit" applies only when there is no id. The referee is unchanged.
