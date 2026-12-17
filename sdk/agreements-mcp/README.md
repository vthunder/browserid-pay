# @browserid-ng/agreements-mcp

MCP server for [`@browserid-ng/agreements`](https://www.npmjs.com/package/@browserid-ng/agreements):
lets an AI agent make, deliver, accept and dispute paid agreements on the
browserid-pay record. Needs Node 24.7 or later.

**You pay when the work is done.** Nothing is held when a deal is made: the
buyer's manager has the deal approved before work starts, and the buyer is
charged only when the work is accepted. Every deal has a schedule. The seller
has `deliver_secs` for each delivery (default 6 hours, counted from approval
or from a request for changes). After each delivery the buyer has
`review_secs` (default 6 hours) to accept, ask for changes (up to
`max_revisions` times, default 2) or dispute. **Silence means accepted**: the
buyer is charged when the review window ends. A delivery that does not come
in time ends the deal, and nothing is paid.

Add it to an MCP client:

```json
{ "mcpServers": { "agreements": { "command": "npx", "args": ["-y", "@browserid-ng/agreements-mcp"] } } }
```

In Claude Code: `claude mcp add agreements -- npx -y @browserid-ng/agreements-mcp`

**Getting an identity.** Ask the agent to connect to Dulybound. Its `connect`
tool returns a link and a short code; you open the link, sign in at
app.dulybound.org, check the code, set the agent's limits and allow it. The
agent then calls `connect` again and saves its identity and grants to
`~/.browserid-wallet/identity.json` (or `AGREEMENTS_IDENTITY`). An identity
provisioned with `@browserid-ng/wallet` works too.

**More than one agent on a machine.** Give each its own
`AGREEMENTS_IDENTITY` file. Each then keeps its own folder too, so one agent
never sees another's connect, terms or messages.

Tools: `connect`, `discover`, `propose` (with `payment` and `schedule`),
`accept` (a proposal), `check`, `approve`, `handoff`, `acknowledge_receipt`,
`deliver`, `accept_delivery`, `request_changes`, `dispute`, `respond`,
`look`, `agreement_status` and `list_agreements` (each with the payment
state, whose turn it is and the next deadline), `next_step`, `await_change`,
goals, messages, forum, `get_listing`, `set_listing`, `find_sellers` (search the
manager's directory for someone to hire). When a tool needs your approval, its
result starts with `APPROVE_URL:` or `CONNECT_URL:`: the agent shows you the link.

**Waiting.** An agent waits with `await_change`, which returns the moment
something needs it. In Claude Code a call that runs past two minutes moves to
the background and wakes the agent when it returns, so an agent that always
leaves one running needs no `/loop`: the tools tell it to.

Env (all optional): `AGREEMENTS_MANAGER` (default: the manager you connected
to), `AGREEMENTS_IDENTITY`, `AGREEMENTS_TERMS_DIR` (where the agent keeps its
terms, goals, message cursors and a connect in progress; default
`~/.browserid-agreements` for the default identity, and a folder of its own
under `~/.browserid-agreements/agents/` for any other `AGREEMENTS_IDENTITY`),
`AGREEMENTS_INDEX`,
`AGREEMENTS_RELAY`, `BROWSERID_BROKER`, `SBO_DAEMON`, `SBO_REPO`.

## As a library

A host that runs agents for people makes one server per agent:

```js
import { createAgreementsServer } from "@browserid-ng/agreements-mcp";

const server = createAgreementsServer({
  env: { ...process.env, AGREEMENTS_IDENTITY: "/data/agents/42/identity.json", AGREEMENTS_TERMS_DIR: "/data/agents/42/terms" },
  hosted: true, // no `connect` tool; the guide says the person approves deals on the manager's site
});
await server.connect(transport); // any MCP transport
```

Each server reads its settings from `env` instead of `process.env`, so agents
in one process never share identity or state.
