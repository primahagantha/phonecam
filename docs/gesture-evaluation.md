# CamWisp gesture evaluation

Use a local CSV with anonymous episode numbers. Keep frames, names, device identifiers and raw landmarks out of the CSV. Each row covers one non-overlapping period. Start the clock when a pose becomes stable. For a negative period start the clock when observation begins.

The following rows are synthetic examples.

```csv
backend,mode,profile,episode,expected,duration_ms,events
landmarks,core_three,default,1,open_palm,2000,open_palm@620
landmarks,core_three,default,2,peace_v,3000,peace_v@560 peace_v@2510
landmarks,core_three,default,3,shaka_call,2000,
landmarks,core_three,default,4,none,60000,
```

Run `python scripts/gesture_eval/episodes.py observations.csv`. The command reads the CSV locally and writes JSON to standard output.

- Select `landmarks` or `silhouette` for the actual backend. Split `default` from `personal` calibration.
- Use `core_three` for open_palm, peace_v and shaka_call. The `all_six` mode adds index_point, pinch_ok and thumbs_up.
- Record the pose that caused each executed command with its millisecond offset, ordered by time. Leave events empty for a miss or a correct rejection. Exclude practice and pointer sessions.
- The matrix counts the first action per episode. Precision divides correct first actions by all commands, including repeats and false triggers. Recall divides correct first actions by positive episodes. Exactly-once success also requires no second command.
- The p95 uses correct first actions only. Report it alongside missed gestures. A null metric indicates a missing denominator. Zero events during negative observation include a one-sided 95% Poisson upper bound. Report the observation hours alongside it.
- Evaluate participants on separate holdout sessions. Do not use development fixtures or the synthetic rows above as product accuracy claims.
