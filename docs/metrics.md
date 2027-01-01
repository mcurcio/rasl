# Metrics

`GET /metrics` on rasl's web server ([web-api.md](web-api.md): how to turn it on, and who can read it) serves the
running graph's metrics in the Prometheus text format: what each node costs, how it fails, how many frames each
sink sent and skipped, and the state of the show and the config. Point a Prometheus scrape at the server's port; there is
nothing to configure in rasl.

```bash
curl -sS http://127.0.0.1:18200/metrics
```

Everything is read when it is asked for. The show thread measures with counters of its own and never waits for
a scrape. A graph of 100 nodes is about 3,500 series.

## Per node

Every `rasl_node_*` series has four labels:

| Label | What it is |
|---|---|
| `node` | The node's id, its graph's path included: `left/inner/wave`. |
| `type` | The node type as `graph { nodes { type } }` of the GraphQL API gives it: `WaveformNode`. |
| `graph` | The path of the graph the node is in: `left/inner`. Empty for the show itself. |
| `graph_type` | The graph type that graph is made from: `Inner`. Empty for the show itself. |

So a family of nodes is a `sum by (type)`, and everything a graph type does wherever it is used is a
`sum by (graph_type)`. A node nested deeper counts for the graph type it is written in, not for the ones around
it; select those by the path (`graph=~"left(/.*)?"`).

| Metric | Type | More labels | Meaning |
|---|---|---|---|
| `rasl_node_pull_seconds` | histogram | | Each pull of the node on the show thread, failed ones included, in wall time: filling its inputs and running it. Not the nodes that feed it, which have their own. |
| `rasl_node_input_seconds_total` | counter | | The part of that spent filling its inputs: routing, slicing, merging and converting its sources' frames. |
| `rasl_node_background_seconds_total` | counter | | How long its background tasks ran off the show thread (a sink's sending task, a schedule), their waits left out. Not what it hands to something it shares with other nodes: the sACN sender, the MQTT connection. |
| `rasl_node_failures_total` | counter | `cause` | Failed pulls: `input` (an input could not take its source's frame), `pull` (the node returned an error) or `panic`. |
| `rasl_node_last_failure_timestamp_seconds` | gauge | | When a pull last failed, Unix time. Absent if none has. |
| `rasl_node_pulls_abandoned_total` | counter | | Pulls that did not happen because a node upstream had just failed. The failure itself is counted at that node only. |
| `rasl_node_disabled_total` | counter | | Times it was disabled for `max_consecutive_errors` failures in a row. |
| `rasl_node_start_failures_total` | counter | | Failed starts. The runtime retries them. |
| `rasl_node_task_panics_total` | counter | | Background tasks that panicked. |
| `rasl_node_state` | gauge | `state` | 1 for the state it is in, 0 for the others: `created`, `running`, `failing`, `disabled`, `start_failed`, `stopped`. |
| `rasl_node_problems_total` | counter | `problem` | Trouble it carried on through ([Problems](#problems)). |
| `rasl_node_frames_offered_total` | counter | | Frames a sink's pull had to send ([Frames a sink does not send](#frames-a-sink-does-not-send)). |
| `rasl_node_frames_sent_total` | counter | | Of those, the ones it handed whole to the network, for every device they were for; a `Recorder`'s, to the disk. |
| `rasl_node_frames_skipped_total` | counter | | Of those, the ones it never tried to send: it was still busy with an earlier frame when a newer one replaced them. |
| `rasl_node_frames_pushed_total` | counter | | Frames a source pushed to its outputs (received sACN, a Home Assistant command). |
| `rasl_node_rate_hertz` | gauge | | The rate it is pulled at. Only for nodes that drive the graph: sinks with an `fps`. |
| `rasl_node_ticks_dropped_total` | counter | | Times it was due and was not pulled, because the show had fallen more than one of its periods behind. Only for nodes that drive the graph. |

What rasl measures about a node starts again from 0 when a config reload rebuilds it, as Prometheus's `rate` and
`increase` expect of a restart. Counts kept by something the node shares and the reload keeps go on: those
of an sACN output, of a `HassState`'s topic, and `rasl_node_ticks_dropped_total`.

While a reload is applied, a node it adds or removes is left out, and one whose type it changes shows
under the old type for a moment. A node is also left out while a failed start of it is tried again.

### Frames a sink does not send

A frame can be lost in two places, each with its own count:

- **The show is late.** The sink was due and never pulled: `rasl_node_ticks_dropped_total`. No frame was made,
  so none was offered.
- **The sink is slow.** It was pulled, and its frame waited behind one still being sent until a newer frame took its
  place: `rasl_node_frames_skipped_total`. The device shows a lower frame rate than the graph makes.

`rasl_node_frames_offered_total` minus `rasl_node_frames_sent_total` is every frame that did not get out, for
whatever reason: skipped, refused, cut short, failed, or waiting right now. The ones that are neither skips nor
waiting are in `rasl_node_problems_total`, which can count one frame more than once (a lookup that failed, and
the frame that had no address). A sent frame left rasl; the protocols do not say whether the device
got it.

What a frame is depends on the sink:

- A `LifxSink`'s frame is for all its targets, and counts as sent only when each took its part. Targets the
  device check refused are left out.
- Sinks that share an sACN output (the same universe and destination) each report that output's whole
  counts, so do not add them up. One's packet replaces the other's every tick, a `sacn_output_shared` problem.
- A Home Assistant entity or `MqttOut` that reports a value offers one only when it changes, and it is sent once
  the broker has it: right away, or on the next connect. `HassEvent` offers each event.
- An entity that Home Assistant and the graph both set offers each change of its `current` input, sent once it is the
  entity's state. Without `current` connected it has no frame counts.

### Problems

`problem` is the name of the log event that reports it, so the log says more: rasl logs most of them once
per outage and counts them every time. These have no log line,
only the count: `ddp_no_address`, `govee_no_address`, `device_check_refused`, `sacn_output_shared`,
`mqtt_state_not_published`, `hass_event_dropped`, `recorder_switch_unset` and `recorder_frame_too_large`.

| Node type | `problem` |
|---|---|
| `DDPSink` | `ddp_no_address`, `ddp_resolve_failed`, `ddp_socket_error`, `ddp_frame_cut`, `ddp_send_error`, `ddp_send_slow` |
| `GoveeLight` | `govee_no_address`, `govee_invalid_payload`, `govee_convert_failed`, `govee_channel_mismatch`, `govee_row_count`, `govee_resolve_failed`, `govee_socket_error`, `govee_send_failed`, and the device check's |
| `LifxSink` | `lifx_client_start_failed`, `lifx_target_unresolved`, `lifx_invalid_payload`, `lifx_hsbk_convert_failed`, `lifx_channel_mismatch`, `lifx_payload_light_mismatch`, `lifx_send_failed`, and the device check's |
| sACN outputs | `sacn_buffer_full`, `sacn_send_failed` (which also fails the node's next pull), `sacn_output_shared` |
| Every Home Assistant entity | `hass_entity_offline`, `hass_discovery_refused` |
| Those Home Assistant sets | `hass_command_adjusted`, `hass_command_refused`, `hass_restore_refused`, `hass_current_refused` |
| Those that report a value, `MqttOut` | `mqtt_state_not_published` (a newer value came before the broker could be reached) |
| `HassEvent` | `hass_event_dropped` |
| `HassState` | `hass_state_refused` |
| `Recorder` | `recorder_no_folder` (`RASL_RECORDINGS_DIR` is unset), `recorder_switch_unset` (a frame came before `on` had a value), `recorder_disk_failed`, `recorder_frame_too_large` (a frame of more values than it can hold at once) |

The device check's are `device_check_unknown`, `device_check_no_answer`, `device_check_failed` and
`device_check_refused` (a frame that went nowhere because every target it was for is refused).

## The show

| Metric | Type | More labels | Meaning |
|---|---|---|---|
| `rasl_tick_seconds` | histogram | | Each tick's work: every pull, and what the runtime does around them. |
| `rasl_tick_lateness_seconds` | histogram | | How long after it was due each tick began. |
| `rasl_ticks_late_total` | counter | | Ticks that began more than 10 ms after they were due. |
| `rasl_last_tick_timestamp_seconds` | gauge | | When the last tick was, Unix time. Absent before the first. |
| `rasl_pushes_superseded_total` | counter | | Pushed frames a newer one replaced before the show took them. |
| `rasl_pushes_deferred_total` | counter | | Tick starts that left pushed frames for the next tick, because a batch was being written. |
| `rasl_buffer_fallbacks_total` | counter | | Frame buffers allocated on the show thread, because a reader still held every spare one. |
| `rasl_frames_freed_on_show_total` | counter | | Frames the show thread freed itself, because the queue that takes them away was full. |
| `rasl_fades_cut_total` | counter | | Crossfades of config reloads cut short for want of room. |
| `rasl_jitter_frames_buffered` | gauge | | Frames in the jitter buffers now. |
| `rasl_jitter_underruns_total` | counter | | Times a jitter buffer's next frame was due and none had arrived. |
| `rasl_jitter_frames_late_total` | counter | | Frames dropped because a newer one had already played. |
| `rasl_jitter_frames_dropped_total` | counter | | Frames dropped because a jitter buffer or its queue was full. |
| `rasl_jitter_frames_on_arrival_total` | counter | | Frames already due when they arrived, played with no smoothing. |
| `rasl_jitter_resets_total` | counter | | Times a jitter buffer started its timing over. |

These come from the statistics the show publishes ten times a second, so they are up to 0.1 s older than the
per-node ones.

## Health and the config

| Metric | Type | More labels | Meaning |
|---|---|---|---|
| `rasl_health` | gauge | `status` | 1 for the status [`GET /health`](web-api.md#health-get-health) reports, 0 for the others: `ok`, `degraded`, `stalled`. |
| `rasl_config_files_readable` | gauge | | Whether the config's root file could be read when rasl last looked. 0 while the running graph's files are gone, though the lights go on. Absent under `--no-watch`. |
| `rasl_config_last_reload_success` | gauge | | Whether the last reload succeeded. Absent before the first. |
| `rasl_config_last_reload_timestamp_seconds` | gauge | | When the last reload ended, Unix time. Absent before the first. |

## Questions they answer

Which nodes cost the most of the show thread, as a share of one core:

```promql
topk(10, rate(rasl_node_pull_seconds_sum[5m]))
```

Which node types, and which graph types:

```promql
sum by (type) (rate(rasl_node_pull_seconds_sum[5m]))
sum by (graph_type) (rate(rasl_node_pull_seconds_sum[5m]))
```

What one pull of each node costs on average, and at the 99th percentile:

```promql
rate(rasl_node_pull_seconds_sum[5m]) / rate(rasl_node_pull_seconds_count[5m])
histogram_quantile(0.99, rate(rasl_node_pull_seconds_bucket[5m]))
```

What the runtime itself costs (ticks less every pull):

```promql
sum(rate(rasl_tick_seconds_sum[5m])) - sum(rate(rasl_node_pull_seconds_sum[5m]))
```

How much of its frames each sink skips, and which sinks lose any:

```promql
rate(rasl_node_frames_skipped_total[5m]) / rate(rasl_node_frames_offered_total[5m])
rate(rasl_node_frames_offered_total[5m]) - rate(rasl_node_frames_sent_total[5m]) > 0
```

What is going wrong now:

```promql
sum by (node, cause) (increase(rasl_node_failures_total[5m])) > 0
sum by (node, problem) (increase(rasl_node_problems_total[5m])) > 0
rasl_node_state{state=~"failing|disabled|start_failed"} == 1
rasl_config_files_readable == 0 or rasl_config_last_reload_success == 0
```

Times are wall times: on a busy machine a node also pays for the moments the show thread was not running.
