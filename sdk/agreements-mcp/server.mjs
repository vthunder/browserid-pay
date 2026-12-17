#!/usr/bin/env node
// MCP server over @browserid-ng/agreements. Identity: the same device
// credential file the browserid wallet keeps (AGREEMENTS_IDENTITY, default
// ~/.browserid-wallet/identity.json — see @browserid-ng/wallet). Warrants the
// human has not yet approved are raised at the broker; the approve URL is
// returned in the tool result so the host can show it.
//
// The agent makes deals on the record. It never signs in to the paymaster:
// its manager (AGREEMENTS_MANAGER) has each deal approved, within the limits
// the person set there, and the buyer pays when the work is done
// (docs/specs/agreement-v2.md).
//
// Env: AGREEMENTS_IDENTITY, BROWSERID_BROKER (https://browserid.me),
//      SBO_DAEMON (https://da.sandmill.org), SBO_REPO (sbo+raw://avail:turing:506/),
//      AGREEMENTS_MANAGER (origin of the manager; without it `check` and `approve` are refused),
//      AGREEMENTS_TERMS_DIR (~/.browserid-agreements for the default identity,
//      else a folder of its own under ~/.browserid-agreements/agents). Chain writes go through the daemon; no chain key.
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { createAgreementsServer } from "./lib.mjs";

const server = createAgreementsServer();
await server.connect(new StdioServerTransport());
const { identity, termsDir, broker } = server.agreementsInfo;
console.error(`browserid-agreements ready — identity ${identity}, state ${termsDir}, broker ${broker}`);
