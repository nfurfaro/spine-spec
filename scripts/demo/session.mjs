// The worked example: a short /spine session specifying offline notes sync. `record.mjs` plays it
// against a real `spine serve`: agent steps go through the CLI, exactly as an agent would send
// them, and the user's rulings are clicked in the real browser UI.
//
// Evidence stays at each axis floor (chat-elicited, none): nothing here was model-checked or
// tested, and the ledger must not say otherwise.

export const draft = {
  type: "set_draft",
  title: "Offline notes sync",
  boundary: {
    state: "notes by id, each a title and a body; per device, its edits not yet synced",
    events: "edit, delete, sync [ext], crash-restart [ext]",
    effects: "persist, push to the sync server, show a conflict",
    outside: "device clocks, network, disk, the sync server's storage",
  },
  properties: [
    { text: "No edit the app has acknowledged is ever lost.", target_tier: "Quint" },
    { text: "Devices that have seen the same edits show the same notes.", target_tier: "Quint" },
    { text: "Replaying a device's log rebuilds exactly the notes it showed.", target_tier: "DST" },
  ],
  taste: ["How a conflict copy is named and shown in the editor"],
};

// Each scenario: the trace the agent pushes, the user's ruling (option index, 0-based, and any
// context typed), and what the agent records from it. `frames` marks scenarios the GIF shows.
export const scenarios = [
  {
    frames: true,
    trace: {
      type: "push_trace",
      lens: "hostile_world",
      title: "The laptop thinks it is two hours later than the phone",
      steps: [
        "Ana's laptop is offline, and its clock is two hours fast.",
        "At 9:00 she deletes a line of Groceries on the laptop. The laptop stamps it 11:00.",
        "At 9:30 she rewrites that line on her phone.",
        "Both devices reconnect.",
      ],
      expected: "The 9:30 rewrite wins: she made it last.",
      actual: "The laptop's delete wins, because its clock says 11:00.",
      options: [
        { text: "Never let a device clock decide which edit wins.", ruling: "never", recommended: true },
        { text: "That's fine: the latest timestamp wins.", ruling: "fine" },
        { text: "It depends on which device is the main one.", ruling: "depends" },
      ],
    },
    ruling: { option: 0, text: "" },
    items: [
      {
        kind: "C",
        text: "A device clock never decides which of two edits wins.",
        witness: "offline laptop two hours fast deletes a line at 9:00 (stamped 11:00); the phone rewrites it at 9:30; the delete wins",
      },
    ],
  },
  {
    frames: true,
    trace: {
      type: "push_trace",
      lens: "edge_case",
      title: "Two devices change the same note while offline",
      steps: [
        "Ana's phone and laptop are both offline.",
        "On the phone she adds milk to Groceries.",
        "On the laptop she adds eggs to the same note.",
        "Both devices reconnect.",
      ],
      expected: "Groceries has both milk and eggs.",
      actual: "The rules don't say: one version of the note replaces the other.",
      options: [
        { text: "Never drop either edit silently.", ruling: "never", recommended: true },
        { text: "That's fine: keep one version; the other is in the history.", ruling: "fine" },
        { text: "It depends on whether they changed the same line.", ruling: "depends" },
      ],
    },
    ruling: { option: 2, text: "Different lines should just merge. If it's the same line, keep both and show me." },
    items: [
      {
        kind: "M",
        text: "Whether two offline edits merge depends on whether they touch the same line, but the state holds whole note bodies, not lines.",
      },
      {
        kind: "C",
        text: "Two concurrent edits are never silently dropped: edits to different lines merge, and edits to the same line keep both, as a conflict copy.",
        witness: "phone adds milk, laptop adds eggs, both offline, both reconnect; one body replaces the other",
      },
    ],
  },
  {
    frames: false,
    trace: {
      type: "push_trace",
      lens: "edge_case",
      title: "A note deleted on one device is edited on another",
      steps: [
        "Ana deletes Old ideas on her phone.",
        "Her tablet has been offline for a week and still has the note. She fixes a typo in it there.",
        "The tablet reconnects.",
      ],
      expected: "Old ideas stays deleted.",
      actual: "No acknowledged edit may be lost (P1), so the note comes back, with the typo fixed.",
      options: [
        { text: "That's fine: an edit brings a deleted note back.", ruling: "fine", recommended: true },
        { text: "Never: a delete always wins.", ruling: "never" },
        { text: "It depends on how big the edit was.", ruling: "depends" },
      ],
    },
    ruling: { option: 0, text: "" },
    items: [
      { kind: "F", text: "An edit made concurrently with a delete may bring the deleted note back." },
    ],
  },
  {
    frames: false,
    trace: {
      type: "push_trace",
      lens: "edge_case",
      title: "Two notes arrive in a different order on each device",
      steps: [
        "Ana edits Groceries, then Trip, on her phone.",
        "Her laptop receives the Trip edit first; her tablet receives Groceries first.",
        "A minute later both have both edits.",
      ],
      expected: "Nobody notices.",
      actual: "For a minute the laptop and the tablet show different notes.",
      options: [
        { text: "That's fine, as long as they end up the same.", ruling: "fine", recommended: true },
        { text: "Never: edits must arrive in the order she made them.", ruling: "never" },
        { text: "It depends on whether the notes link to each other.", ruling: "depends" },
      ],
    },
    ruling: { option: 0, text: "" },
    items: [
      { kind: "F", text: "Devices may receive edits to different notes in different orders, as long as they converge (P2)." },
    ],
  },
  {
    frames: true,
    trace: {
      type: "push_trace",
      lens: "attacker",
      title: "A deleted password comes back from an old tablet",
      steps: [
        "Ana pasted the Wi-Fi password into a note, then deleted the note.",
        "Her old tablet, offline for a month, still holds it.",
        "Her nephew borrows the tablet, opens the note and adds a smiley.",
        "The tablet reconnects.",
      ],
      expected: "The password stays gone.",
      actual: "F1 brings the note back, password included, to every device.",
      options: [
        { text: "Never: an edit to a copy that hadn't seen the delete can't undo it.", ruling: "never", recommended: true },
        { text: "That's fine: that is what F1 says.", ruling: "fine" },
        { text: "It depends on how old the copy is.", ruling: "depends" },
      ],
      conflict_with: ["F1"],
    },
    ruling: { option: 0, text: "Keep the smiley edit on the tablet if you must, but don't sync the note back." },
    items: [
      {
        kind: "C",
        text: "An edit to a copy that had not seen a delete never brings the deleted note back; it stays on that device as a recovered draft.",
        witness: "note deleted; a month-old offline copy is edited and reconnects; the note returns to every device",
        supersedes: ["F1"],
      },
    ],
  },
];

// After the adversary: the missing concept becomes state, and the audit names host contracts.
export const growState = {
  ...draft,
  boundary: {
    ...draft.boundary,
    state: "notes by id, each a title and a list of lines with stable ids; per device, its edits not yet synced and the deletes it has seen",
  },
  properties: draft.properties.map((p, i) => ({ id: `P${i + 1}`, ...p })),
};

export const resolveM1 = {
  type: "resolve_missing",
  item_id: "M1",
  resolution: "the state now holds each note as lines with stable ids, so edits to different lines merge",
};

export const hostContracts = {
  ...growState,
  host_contracts: [
    { id: "H1", promise: "A write the disk has acknowledged (fsync) survives a crash.", provider: "the OS and filesystem", check: "planned: crash-restart faults in a DST harness" },
    { id: "H2", promise: "The sync server delivers every edit it accepted at least once, to every device.", provider: "the sync server" },
  ],
};
