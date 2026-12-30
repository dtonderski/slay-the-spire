#!/usr/bin/env node

const fs = require("fs");
const path = require("path");

function usage() {
  console.error("Usage:");
  console.error("  node simulator/tools/communication/trace_tools.js validate <trace.jsonl>");
  console.error("  node simulator/tools/communication/trace_tools.js report <trace.jsonl>");
  process.exit(2);
}

function readTrace(filePath) {
  return fs
    .readFileSync(filePath, "utf8")
    .split(/\r?\n/)
    .filter((line) => line.trim().length > 0)
    .map((line, index) => {
      try {
        return JSON.parse(line);
      } catch (error) {
        throw new Error(`${filePath}:${index + 1}: ${error.message}`);
      }
    });
}

function matchingResponseSteps(records) {
  const responseSteps = new Set();
  for (const record of records) {
    if (record.type === "state" || record.type === "error") {
      responseSteps.add(record.step);
    }
  }
  return responseSteps;
}

function missingActionResponses(records) {
  const responseSteps = matchingResponseSteps(records);
  return records
    .map((record, index) => ({ record, index }))
    .filter(({ record }) => record.type === "action" && !responseSteps.has(record.step));
}

function isPassivePollAction(record) {
  return (
    record?.type === "action" &&
    typeof record.command === "string" &&
    record.command.trim().toUpperCase() === "STATE" &&
    record.command_meta?.source === "passive_poll"
  );
}

function summarize(records) {
  const states = records.filter((record) => record.type === "state").length;
  const errors = records.filter((record) => record.type === "error").length;
  const actionRecords = records.filter((record) => record.type === "action");
  const actions = actionRecords.length;
  const passivePolls = actionRecords.filter(isPassivePollAction).length;
  const controlActions = actions - passivePolls;
  const commandAccepts = records.filter((record) => record.type === "command_accept").length;
  const commandObservedTimeouts = records.filter((record) => record.type === "command_observed_timeout").length;
  const floors = new Set();
  const encounters = new Set();
  const seeds = new Set();
  const starts = [];
  const rooms = [];
  const bosses = new Set();
  const eliteRoomKeys = new Set();
  const bossRoomKeys = new Set();
  let deaths = 0;
  let lastRoomKey = "";
  let lastState = null;
  for (const record of records) {
    if (record.type === "action" && /^START\s+/i.test(record.command || "")) {
      starts.push({ step: record.step, command: record.command });
    }
    const gs = record.message?.game_state;
    if (!gs) continue;
    lastState = gs;
    if (gs.floor != null) floors.add(gs.floor);
    if (gs.seed != null) seeds.add(gs.seed);
    if (gs.act_boss) bosses.add(gs.act_boss);
    if (gs.screen_type === "GAME_OVER" || gs.current_hp === 0) deaths += 1;
    if (gs.floor != null && gs.room_type) {
      const roomKey = `${gs.floor}:${gs.room_type}:${gs.room_phase || ""}`;
      if (roomKey !== lastRoomKey) {
        const roomCountKey = `${gs.floor}:${gs.room_type}`;
        if (/Elite/i.test(gs.room_type)) eliteRoomKeys.add(roomCountKey);
        if (/Boss/i.test(gs.room_type)) bossRoomKeys.add(roomCountKey);
        rooms.push({
          floor: gs.floor,
          room_type: gs.room_type,
          room_phase: gs.room_phase || null,
          screen_type: gs.screen_type || null,
        });
        lastRoomKey = roomKey;
      }
    }
    const monsters = gs.combat_state?.monsters?.map((monster) => monster.id || monster.name).join("+");
    if (monsters) encounters.add(monsters);
  }
  return {
    records: records.length,
    states,
    errors,
    actions,
    control_actions: controlActions,
    passive_polls: passivePolls,
    command_accepts: commandAccepts,
    command_observed_timeouts: commandObservedTimeouts,
    starts,
    seeds: [...seeds],
    act_bosses: [...bosses],
    deaths,
    max_floor: floors.size ? Math.max(...floors) : null,
    elite_rooms: eliteRoomKeys.size,
    boss_rooms: bossRoomKeys.size,
    terminal: summarizeTerminal(lastState),
    coverage: summarizeCoverage({
      actions,
      controlActions,
      deaths,
      maxFloor: floors.size ? Math.max(...floors) : null,
      eliteRooms: eliteRoomKeys.size,
      bossRooms: bossRoomKeys.size,
      lastState,
    }),
    rooms,
    encounters: [...encounters],
  };
}

function summarizeTerminal(gameState) {
  if (!gameState) return { kind: "no_state" };
  if (gameState.screen_type === "GAME_OVER" || gameState.current_hp === 0) {
    return {
      kind: "death",
      floor: gameState.floor ?? null,
      screen_type: gameState.screen_type ?? null,
      room_type: gameState.room_type ?? null,
    };
  }
  if (gameState.screen_type === "COMBAT_REWARD") {
    return {
      kind: "reward_screen",
      floor: gameState.floor ?? null,
      room_type: gameState.room_type ?? null,
      rewards: gameState.screen_state?.rewards?.map((reward) => reward.reward_type).filter(Boolean) || [],
    };
  }
  if (gameState.screen_type === "MAP") {
    return {
      kind: "map",
      floor: gameState.floor ?? null,
      room_type: gameState.room_type ?? null,
    };
  }
  return {
    kind: "in_progress",
    floor: gameState.floor ?? null,
    screen_type: gameState.screen_type ?? null,
    room_type: gameState.room_type ?? null,
    room_phase: gameState.room_phase ?? null,
  };
}

function summarizeCoverage({ actions, controlActions, deaths, maxFloor, eliteRooms, bossRooms, lastState }) {
  const terminal = summarizeTerminal(lastState);
  const scoredActions = controlActions ?? actions;
  const score =
    scoredActions +
    (maxFloor || 0) * 10 +
    eliteRooms * 25 +
    bossRooms * 50 -
    deaths * 50 +
    (terminal.kind === "map" ? 10 : 0) +
    (terminal.kind === "reward_screen" ? 5 : 0);
  return {
    score,
    has_death: deaths > 0,
    reached_elite: eliteRooms > 0,
    reached_boss: bossRooms > 0,
    ended_cleanly: terminal.kind === "map" || terminal.kind === "reward_screen" || terminal.kind === "death",
  };
}

function startRecords(records) {
  return records
    .map((record, index) => ({ record, index }))
    .filter(({ record }) => record.type === "action" && /^START\s+/i.test(record.command || ""));
}

function isPreStartPreamble(record) {
  if (record?.type !== "state") return false;
  const gs = record.message?.game_state;
  return record.message?.in_game === false || !gs || gs.screen_type === "MAIN_MENU";
}

function splitRuns(records, sourcePath = "") {
  const starts = startRecords(records);
  return starts.map((start, runIndex) => {
    const next = starts[runIndex + 1];
    const firstIndex =
      start.index > 0 && isPreStartPreamble(records[start.index - 1])
        ? start.index - 1
        : start.index;
    const lastIndex = next ? next.index : records.length;
    const runRecords = records.slice(firstIndex, lastIndex);
    const validation = validate(runRecords);
    return {
      run_index: runIndex,
      source_trace: sourcePath ? path.basename(sourcePath) : null,
      start_step: start.record.step,
      command: start.record.command,
      first_line: firstIndex + 1,
      last_line_exclusive: lastIndex + 1,
      validation,
    };
  });
}

function bestRun(runs) {
  if (!runs.length) return null;
  return [...runs].sort((a, b) => {
    const aScore = a.validation.summary.coverage?.score ?? Number.NEGATIVE_INFINITY;
    const bScore = b.validation.summary.coverage?.score ?? Number.NEGATIVE_INFINITY;
    if (bScore !== aScore) return bScore - aScore;
    return (b.validation.summary.actions ?? 0) - (a.validation.summary.actions ?? 0);
  })[0];
}

function report(records, sourcePath = "") {
  const validation = validate(records);
  const runs = splitRuns(records, sourcePath);
  return {
    validation,
    runs,
    best_run: bestRun(runs),
  };
}

function validate(records) {
  const missing = missingActionResponses(records).map(({ record, index }) => ({
    line: index + 1,
    step: record.step,
    command: record.command,
  }));
  return { ok: missing.length === 0, missing, summary: summarize(records) };
}

if (require.main === module) {
  const [command, inputPath] = process.argv.slice(2);
  if (!command || !inputPath) usage();

  if (command === "validate") {
    const result = validate(readTrace(inputPath));
    console.log(JSON.stringify(result, null, 2));
    process.exit(result.ok ? 0 : 1);
  }

  if (command === "report") {
    const result = report(readTrace(inputPath), inputPath);
    console.log(JSON.stringify(result, null, 2));
    process.exit(result.validation.ok ? 0 : 1);
  }

  usage();
}

module.exports = {
  bestRun,
  isPassivePollAction,
  missingActionResponses,
  readTrace,
  report,
  summarize,
  summarizeCoverage,
  summarizeTerminal,
  splitRuns,
  startRecords,
  validate,
};
