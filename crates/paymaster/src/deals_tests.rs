//! agreement-v2: approvals, the deal's clock, charges, debts, status and
//! funding. The fixtures (record, publisher, people) are agreement-v1's.

use super::*;
use crate::agreements::tests::{chained_presentation, commit_scope, presentation, proposal_for, request_for, setup, Setup, ALICE, ALICE_PERSON, BOB, BOB_PERSON, FUND, JUDGE, MANAGER, ME, T0};
use crate::grant::{FUND_SCOPE, READ_SCOPE, SETUP_SCOPE};
use browserid_core::device::{Cap, ScopeEntry, ScopeParams};
use std::collections::HashMap;
use std::sync::Mutex;

/// The usual schedule: an hour to deliver, an hour to review, two rounds of
/// changes.
const SCHED: (i64, i64, i64) = (3600, 3600, 2);
const HOUR: i64 = 3600;

fn charge_scope(amount: &str, window: Option<&str>) -> ScopeEntry {
    ScopeEntry::Parameterized(ScopeParams {
        scope: CHARGE_SCOPE.into(), mode: None,
        cap: Some(Cap { amount: amount.into(), currency: "USD".into(), window: window.map(String::from) }),
        counterparties: None, max_duration: None, min_reputation: None,
    })
}

/// The v2 money part: 50.00 + 0.50 + 5.00 + 1% (0.50); a hold of 56.00.
fn money2(tag: &str, price: &str, payment: &str, (d, r, m): (i64, i64, i64)) -> Value {
    json!({ "v": 2, "salt": format!("money-salt-{tag}"), "price": { "amount": price, "currency": "USD" },
        "fees": { "paymaster": "0.50", "adjudicator": "5.00" },
        "contribution": { "recipient": FUND, "percentage": 1.0 },
        "payment": payment, "schedule": { "deliver_secs": d, "review_secs": r, "max_revisions": m } })
}

/// A v2 proposal for `money`. Alice's agent proposes; it pays unless
/// `bob_pays`.
fn proposal2(money: &Value, bob_pays: bool) -> Value {
    let mut p = proposal_for(money);
    p["v"] = json!(2);
    p["payment"] = money["payment"].clone();
    p["schedule"] = money["schedule"].clone();
    p["expires_at"] = json!(T0 + 100 * DAY);
    if bob_pays {
        p["roles"] = json!({ "payer": BOB, "payee": ALICE });
    }
    p
}

struct D {
    id: String,
    money: Value,
}

impl Setup {
    /// Alice's grant to her manager: pay:charge, 1000.00 every 30 days.
    fn charge_grant(&self) -> String {
        presentation(&self.issuer, ALICE_PERSON, MANAGER, vec![charge_scope("1000.00", Some("P30D"))], 1)
    }
    fn grant_of(&self, person: &str, scopes: Vec<ScopeEntry>, idx: u64) -> String {
        presentation(&self.issuer, person, MANAGER, scopes, idx)
    }
    /// Put a v2 deal on the record.
    fn deal(&self, tag: &str) -> D {
        self.deal_on(money2(tag, "50.00", "on_completion", SCHED), false)
    }
    fn deal_on(&self, money: Value, bob_pays: bool) -> D {
        D { id: self.agree_on(proposal2(&money, bob_pays)), money }
    }
    async fn approve_as(&self, grant: &str, d: &D) -> Result<Deal, Refusal> {
        approve(&self.cx(), request_for(grant, &d.id, d.money.clone())).await
    }
    async fn approved(&self, d: &D) {
        self.approve_as(&self.charge_grant(), d).await.unwrap_or_else(|e| panic!("approve: {} {:?}", e.error, e.detail));
    }
    async fn refusal(&self, grant: &str, d: &D) -> &'static str {
        self.approve_as(grant, d).await.expect_err("refused").error
    }
    async fn look2(&self, id: &str) -> Deal {
        look(&self.cx(), id).await.unwrap_or_else(|e| panic!("look: {} {:?}", e.error, e.detail))
    }
    fn deal_row(&self, id: &str) -> Deal {
        self.db.with(|c| Ok(get(c, id)?)).unwrap().unwrap()
    }
    /// A party's evidence entry, `secs` after the record's start.
    fn ev_at(&self, secs: i64, id: &str, eid: &str, who: &str, kind: &str) {
        self.chain.set(secs);
        self.evidence(id, eid, who, kind);
    }
    fn credit(&self, who: &str, minor: i64) {
        self.db.with(|c| Db::adjust(c, who, "USD", minor, "credit", None)).unwrap();
    }
    fn attestations(&self) -> Vec<(String, String, Value)> {
        self.publisher.attestations.lock().unwrap().clone()
    }
    async fn status_of(&self, presentation: &str) -> Result<Value, Refusal> {
        crate::accounts::status(&self.verify, &self.db, self.chain.as_ref(), "USD", presentation).await
    }
}

fn funding(last: &Mutex<HashMap<String, std::time::Instant>>) -> crate::accounts::TestCredit<'_> {
    crate::accounts::TestCredit { on: true, max_minor: 50_000, ceiling_minor: 100_000, currency: "USD", last }
}

// ---------------------------------------------------------------------------
// Approval.

#[tokio::test]
async fn an_approval_writes_approved_and_a_repeat_returns_the_first_result() {
    let s = setup();
    let d = s.deal("a1");
    let first = s.approve_as(&s.charge_grant(), &d).await.unwrap();
    assert_eq!(approved_view(&first), json!({ "state": "approved", "held": false }));
    assert_eq!(s.my_entry(&d.id, "approved"), Some(json!({ "v": 2, "id": d.id, "held": false })));
    assert_eq!(s.bal(ALICE_PERSON), 100_000, "nothing is taken at approval");
    assert_eq!(public_view(&first), json!({ "id": d.id, "state": "approved", "outcome": null }));

    // A held deal places a hold, which a repeat does not place again.
    let h = s.deal_on(money2("a2", "50.00", "held", SCHED), false);
    let held = s.approve_as(&s.charge_grant(), &h).await.unwrap();
    assert_eq!(approved_view(&held), json!({ "state": "approved", "held": true, "hold_expires_at": T0 + 604_800 }));
    assert_eq!(s.my_entry(&h.id, "approved").unwrap()["hold_expires_at"], T0 + 604_800);
    let avail = || s.db.with(|c| Ok(available(c, ALICE_PERSON)?)).unwrap();
    assert_eq!(avail(), 100_000 - 5_600);
    s.approve_as(&s.charge_grant(), &h).await.unwrap();
    assert_eq!(avail(), 100_000 - 5_600);
    assert_eq!(s.chain.count(&record::writer_path(&h.id, ME), "approved"), 1);

    // A lost entry is written again by a look.
    s.chain.remove(&record::writer_path(&d.id, ME), "approved");
    s.look2(&d.id).await;
    assert!(s.my_entry(&d.id, "approved").is_some());
}

#[tokio::test]
async fn approval_refuses_in_order() {
    let s = setup();
    let d = s.deal("r1");
    // 1. pay:charge (with a cap, or under the internal one), and nothing else.
    for scopes in [vec![commit_scope("1000.00", None)], vec![ScopeEntry::Bare(SETUP_SCOPE.into())], vec![ScopeEntry::Bare(READ_SCOPE.into())]] {
        assert_eq!(s.refusal(&s.grant_of(ALICE_PERSON, scopes, 2), &d).await, "no_grant");
    }
    let chained = chained_presentation(&s.issuer, ALICE_PERSON, MANAGER, ALICE, vec![charge_scope("1000.00", None)], 60);
    assert_eq!(s.refusal(&chained, &d).await, "no_grant");

    // 2. A contract, and a v2 one.
    let m = money2("r2", "50.00", "on_completion", SCHED);
    let lone = D { id: record::agreement_id(&proposal2(&m, false)), money: m.clone() };
    s.chain.put_for(&record::writer_path(&lone.id, ALICE), "proposal", ALICE, ALICE_PERSON, proposal2(&m, false));
    assert_eq!(s.refusal(&s.charge_grant(), &lone).await, "no_contract");
    let v1 = D { id: s.agree("r3"), money: crate::agreements::tests::money_part("r3", None) };
    assert_eq!(s.refusal(&s.charge_grant(), &v1).await, "escrow_retired");

    // 3. This paymaster.
    let m = money2("r4", "50.00", "on_completion", SCHED);
    let mut p = proposal2(&m, false);
    p["paymaster"] = json!("other@dsp.test");
    let other = D { id: s.agree_on(p), money: m };
    assert_eq!(s.refusal(&s.charge_grant(), &other).await, "wrong_paymaster");

    // 4. The paying agent acts for the account.
    let bobs = s.grant_of(BOB_PERSON, vec![charge_scope("1000.00", None)], 3);
    assert_eq!(s.refusal(&bobs, &d).await, "not_your_agent");

    // 5. The terms.
    let mut wrong = s.deal("r5");
    wrong.money["price"]["amount"] = json!("40.00");
    assert_eq!(s.refusal(&s.charge_grant(), &wrong).await, "terms_mismatch");
    let m = money2("r6", "50.00", "on_completion", SCHED);
    let mut p = proposal2(&m, false);
    p["schedule"]["max_revisions"] = json!(1);
    let clear = D { id: s.agree_on(p), money: m };
    assert_eq!(s.refusal(&s.charge_grant(), &clear).await, "terms_mismatch");
    let mut low = money2("r7", "50.00", "on_completion", SCHED);
    low["fees"]["paymaster"] = json!("0.10");
    assert_eq!(s.refusal(&s.charge_grant(), &s.deal_on(low, false)).await, "fee_too_low");
    let mut eur = money2("r8", "50.00", "on_completion", SCHED);
    eur["price"]["currency"] = json!("EUR");
    assert_eq!(s.refusal(&s.charge_grant(), &s.deal_on(eur, false)).await, "unsupported_currency");
    for (i, sched) in [(0, 3600, 2), (3600, -1, 2), (3600, 3600, 11)].into_iter().enumerate() {
        let bad = s.deal_on(money2(&format!("r9{i}"), "50.00", "on_completion", sched), false);
        assert_eq!(s.refusal(&s.charge_grant(), &bad).await, "bad_schedule");
    }

    // 6. Holds: only where offered, and only for a deal that fits.
    let long = s.deal_on(money2("r10", "50.00", "held", (3 * DAY, DAY, 1)), false);
    assert_eq!(s.refusal(&s.charge_grant(), &long).await, "does_not_fit_hold", "8 days and a day for a dispute do not fit 7");
    let fits = s.deal_on(money2("r11", "50.00", "held", (3 * DAY, DAY, 0)), false);
    s.approved(&fits).await;
    let mut no_holds = setup();
    no_holds.hold_secs = 0;
    let h = no_holds.deal_on(money2("r12", "50.00", "held", SCHED), false);
    assert_eq!(no_holds.refusal(&no_holds.charge_grant(), &h).await, "holds_not_offered");

    // 7. Deal limits: 100.00 for people with no deals yet.
    let big = s.deal_on(money2("r13", "100.01", "on_completion", SCHED), false);
    assert_eq!(s.refusal(&s.charge_grant(), &big).await, "over_deal_limit");

    // 9. The ceiling, per (account, manager).
    let small = presentation(&s.issuer, ALICE_PERSON, "other-manager@dulybound.test", vec![charge_scope("60.00", None)], 4);
    let first = s.deal("r14");
    s.approve_as(&small, &first).await.unwrap();
    assert_eq!(s.refusal(&small, &s.deal("r15")).await, "over_ceiling");

    // 10. The payer can pay: Bob has never been funded.
    let bob_pays = s.deal_on(money2("r16", "50.00", "on_completion", SCHED), true);
    assert_eq!(s.refusal(&bobs, &bob_pays).await, "payment_failed");
    s.credit(BOB_PERSON, 1_000);
    s.approve_as(&bobs, &bob_pays).await.unwrap();
    let bob_holds = s.deal_on(money2("r17", "50.00", "held", SCHED), true);
    assert_eq!(s.refusal(&bobs, &bob_holds).await, "payment_failed", "10.00 does not cover a hold of 56.00");
}

// ---------------------------------------------------------------------------
// The clock.

#[tokio::test]
async fn an_acknowledgement_charges_and_pays_everyone() {
    let s = setup();
    let d = s.deal("c1");
    s.approved(&d).await;
    assert_eq!(s.look2(&d.id).await.state, "approved");
    s.ev_at(10, &d.id, "ev_d", BOB, "delivery");
    assert_eq!(s.look2(&d.id).await.state, "delivered");
    s.ev_at(20, &d.id, "ev_a", ALICE, "acknowledgement");
    let done = s.look2(&d.id).await;
    assert_eq!((done.state.as_str(), done.accepted.as_deref()), ("paid", Some("acknowledged")));
    assert_eq!(s.bal(ALICE_PERSON), 100_000 - 5_100);
    assert_eq!((s.bal(BOB_PERSON), s.bal(FUND), s.bal("paymaster"), s.bal(JUDGE)), (5_000, 50, 50, 0));
    assert_eq!(s.my_entry(&d.id, "paid"), Some(json!({ "v": 2, "id": d.id, "accepted": "acknowledged", "late": false, "value_band": "10-100", "currency": "USD" })));
    let a = s.attestations();
    assert_eq!(a.len(), 2);
    assert!(a.iter().all(|(_, k, v)| k == "agreement:settled" && v["outcome"] == "acknowledged" && v["value_band"] == "10-100"));
    // Looking again changes nothing.
    s.look2(&d.id).await;
    assert_eq!((s.bal(BOB_PERSON), s.attestations().len()), (5_000, 2));
}

#[tokio::test]
async fn silence_through_the_review_window_accepts() {
    let s = setup();
    let d = s.deal("c2");
    s.approved(&d).await;
    // An acknowledgement before a delivery, or one that says no, is not one.
    s.ev_at(5, &d.id, "ev_early", ALICE, "acknowledgement");
    s.ev_at(10, &d.id, "ev_d", BOB, "delivery");
    s.chain.put_for(&record::evidence_path(&d.id, ALICE), "ev_no", ALICE, ALICE_PERSON, json!({ "v": 1, "id": d.id, "by": ALICE, "kind": "acknowledgement", "ok": false }));
    s.chain.set(10 + HOUR);
    assert_eq!(s.look2(&d.id).await.state, "delivered", "the window has not passed");
    // The timer finds it once it has.
    s.chain.set(11 + HOUR);
    tick(&s.cx()).await;
    let done = s.deal_row(&d.id);
    assert_eq!((done.state.as_str(), done.accepted.as_deref()), ("paid", Some("silence")));
    assert_eq!(s.bal(BOB_PERSON), 5_000);
    assert_eq!(s.my_entry(&d.id, "paid").unwrap()["accepted"], "silence");
}

#[tokio::test]
async fn changes_start_a_new_round_up_to_the_most_allowed() {
    let s = setup();
    let d = s.deal_on(money2("c4", "50.00", "on_completion", (HOUR, HOUR, 1)), false);
    s.approved(&d).await;
    s.ev_at(10, &d.id, "ev_d1", BOB, "delivery");
    s.ev_at(20, &d.id, "ev_c1", ALICE, "changes");
    assert_eq!(s.look2(&d.id).await.state, "changes");
    // The new round's delivery is due an hour after the changes, not after approval.
    s.ev_at(20 + HOUR, &d.id, "ev_d2", BOB, "delivery");
    assert_eq!(s.look2(&d.id).await.state, "delivered");
    // A second request for changes is past the most allowed: ignored, and
    // the window keeps running to silence.
    s.ev_at(30 + HOUR, &d.id, "ev_c2", ALICE, "changes");
    assert_eq!(s.look2(&d.id).await.state, "delivered");
    s.chain.set(21 + 2 * HOUR);
    let done = s.look2(&d.id).await;
    assert_eq!((done.state.as_str(), done.accepted.as_deref()), ("paid", Some("silence")));
}

#[tokio::test]
async fn a_missed_delivery_ends_the_deal_with_nothing_charged_and_the_hold_released() {
    let s = setup();
    let d = s.deal_on(money2("c5", "50.00", "held", SCHED), false);
    s.approved(&d).await;
    let avail = || s.db.with(|c| Ok(available(c, ALICE_PERSON)?)).unwrap();
    assert_eq!(avail(), 100_000 - 5_600);
    s.chain.set(HOUR);
    assert_eq!(s.look2(&d.id).await.state, "approved", "due at A + deliver_secs exactly");
    // A delivery after the round's end is no delivery.
    s.ev_at(HOUR + 1, &d.id, "ev_late", BOB, "delivery");
    let done = s.look2(&d.id).await;
    assert_eq!(done.state, "ended");
    assert_eq!((s.bal(ALICE_PERSON), avail()), (100_000, 100_000));
    for e in ["paid", "failed", "unpaid", "settled", "refunded"] {
        assert!(s.my_entry(&d.id, e).is_none(), "{e}");
    }
    // And it stays ended.
    s.ev_at(HOUR + 2, &d.id, "ev_ack", ALICE, "acknowledgement");
    assert_eq!(s.look2(&d.id).await.state, "ended");

    // A missed round after changes ends it too.
    let d = s.deal("c6");
    s.approved(&d).await;
    s.ev_at(HOUR + 10, &d.id, "ev_d", BOB, "delivery");
    s.ev_at(HOUR + 20, &d.id, "ev_c", ALICE, "changes");
    s.chain.set(2 * HOUR + 21);
    assert_eq!(s.look2(&d.id).await.state, "ended");
}

#[test]
fn the_clock_reads_rounds_in_record_order() {
    let d = Deal {
        id: "x".into(), state: "approved".into(), payer: "p".into(), payee: "q".into(), payer_account: "P".into(), payee_account: "Q".into(),
        manager: "m".into(), adjudicator: "j".into(), price_minor: 100, paymaster_fee_minor: 0, adjudicator_fee_minor: 0, contribution: "null".into(),
        currency: "USD".into(), deliver_secs: 10, review_secs: 5, max_revisions: 1, held: false, hold_minor: 100, hold_active: false, hold_expires_at: None,
        captured_minor: 0, approved_time: 100, disputed_time: None, refused: None, accepted: None, outcome: None, charged_price_minor: None, failed_time: None, unpaid_time: None,
    };
    let ev = |block: u64, time: i64, by: &str, kind: &str| ObjectView {
        path: String::new(), id: format!("ev{block}"), creator: by.into(), grantor: None,
        value: json!({ "kind": kind }), confirmed: true, block: Some(block), time: Some(time), position: None,
    };
    assert_eq!(clock(&d, 100, None, &[], 110), Clock::Open("approved"));
    assert_eq!(clock(&d, 100, None, &[], 111), Clock::Missed);
    // A delivery at A itself does not count; one at A + deliver_secs does.
    assert_eq!(clock(&d, 100, None, &[ev(1, 100, "q", "delivery")], 111), Clock::Missed);
    assert_eq!(clock(&d, 100, None, &[ev(1, 110, "q", "delivery")], 115), Clock::Open("delivered"));
    assert_eq!(clock(&d, 100, None, &[ev(1, 110, "q", "delivery")], 116), Clock::Accepted("silence"));
    // The payer's delivery is not one; the payee's acknowledgement is not one.
    assert_eq!(clock(&d, 100, None, &[ev(1, 105, "p", "delivery")], 111), Clock::Missed);
    assert_eq!(clock(&d, 100, None, &[ev(1, 105, "q", "delivery"), ev(2, 106, "q", "acknowledgement")], 108), Clock::Open("delivered"));
    // A dispute stops the clock, even before a delivery; one at or before A does not count.
    assert_eq!(clock(&d, 100, None, &[ev(1, 101, "q", "dispute")], 500), Clock::Disputed(101));
    assert_eq!(clock(&d, 100, None, &[ev(1, 100, "p", "dispute")], 105), Clock::Open("approved"));
    // A dispute after the deal was accepted comes too late.
    assert_eq!(clock(&d, 100, None, &[ev(1, 105, "q", "delivery"), ev(2, 106, "p", "acknowledgement"), ev(3, 107, "p", "dispute")], 108), Clock::Accepted("acknowledged"));
    assert_eq!(clock(&d, 100, None, &[ev(1, 105, "q", "delivery"), ev(2, 111, "p", "dispute")], 120), Clock::Accepted("silence"));
    // Record order decides "after the approval": a delivery in the approval's
    // own block-time second counts once it comes later in the record.
    assert_eq!(clock(&d, 100, Some(5), &[ev(6, 100, "q", "delivery")], 104), Clock::Open("delivered"));
    assert_eq!(clock(&d, 100, Some(5), &[ev(5, 100, "q", "delivery")], 104), Clock::Open("approved"));
    // A redelivery in the same second as the request for changes counts too.
    assert_eq!(clock(&d, 100, Some(5), &[ev(6, 101, "q", "delivery"), ev(7, 102, "p", "changes"), ev(8, 102, "q", "delivery")], 104), Clock::Open("delivered"));
}

// ---------------------------------------------------------------------------
// Disputes and rulings.

/// A deal Alice disputed after Bob delivered.
async fn disputed(s: &Setup, tag: &str, payment: &str) -> String {
    let d = s.deal_on(money2(tag, "50.00", payment, SCHED), false);
    s.approved(&d).await;
    s.ev_at(10, &d.id, "ev_d", BOB, "delivery");
    s.ev_at(20, &d.id, "ev_x", ALICE, "dispute");
    let e = s.look2(&d.id).await;
    assert_eq!((e.state.as_str(), e.disputed_time), ("disputed", Some(T0 + 20)));
    d.id
}

#[tokio::test]
async fn a_dispute_stops_the_clock_and_a_ruling_decides() {
    // For the payee; the payer bears the fee.
    let s = setup();
    let id = disputed(&s, "d1", "on_completion").await;
    s.ev_at(30, &id, "ev_a", ALICE, "acknowledgement");
    s.chain.set(10 * HOUR);
    assert_eq!(s.look2(&id).await.state, "disputed", "neither an acknowledgement nor silence ends a dispute");
    s.sealed_ruling(&id, JUDGE, json!({ "outcome": "payee", "fee": "payer", "reasoning": "delivered" }));
    let e = s.look2(&id).await;
    assert_eq!((e.state.as_str(), e.accepted.as_deref(), e.outcome.as_deref()), ("paid", Some("ruled"), Some("payee")));
    assert_eq!(s.bal(ALICE_PERSON), 100_000 - 5_600);
    assert_eq!((s.bal(BOB_PERSON), s.bal(JUDGE), s.bal(FUND), s.bal("paymaster")), (5_000, 500, 50, 50));
    assert_eq!(s.my_entry(&id, "paid").unwrap()["accepted"], "ruled");

    // For the payer; "escrow" reads as the payer bearing the fee.
    let s = setup();
    let id = disputed(&s, "d2", "on_completion").await;
    s.sealed_ruling(&id, JUDGE, json!({ "outcome": "payer", "fee": "escrow", "reasoning": "not delivered" }));
    let e = s.look2(&id).await;
    assert_eq!(e.state, "ended", "a ruling for the buyer paid at once is no purchase");
    assert_eq!((s.bal(ALICE_PERSON), s.bal(BOB_PERSON), s.bal(JUDGE), s.bal(FUND)), (100_000 - 500, 0, 500, 0));
    assert!(s.my_entry(&id, "paid").is_none());

    // A split; the payee bears the fee, out of what it earned.
    let s = setup();
    let id = disputed(&s, "d3", "on_completion").await;
    s.sealed_ruling(&id, JUDGE, json!({ "outcome": "split", "split": { "payee": "30.00", "payer": "20.00" }, "fee": "payee", "reasoning": "half done" }));
    let e = s.look2(&id).await;
    assert_eq!((e.state.as_str(), e.charged_price_minor), ("paid", Some(3_000)));
    assert_eq!(s.bal(ALICE_PERSON), 100_000 - 3_000 - 50 - 30);
    assert_eq!((s.bal(BOB_PERSON), s.bal(JUDGE), s.bal(FUND)), (3_000 - 500, 500, 30));

    // A split that does not add up moves nothing, and says why.
    let s = setup();
    let id = disputed(&s, "d4", "on_completion").await;
    s.sealed_ruling(&id, JUDGE, json!({ "outcome": "split", "split": { "payee": "30.00", "payer": "30.00" }, "fee": "payer", "reasoning": "x" }));
    let e = s.look2(&id).await;
    assert_eq!((e.state.as_str(), e.refused.as_deref()), ("disputed", Some("ruling_does_not_add_up")));
    assert_eq!(public_view(&e)["refused"], "ruling_does_not_add_up");
    assert_eq!(s.bal(ALICE_PERSON), 100_000);
}

#[tokio::test]
async fn a_ruling_against_a_payee_who_cannot_pay_the_fee_is_their_debt() {
    let s = setup();
    let id = disputed(&s, "d5", "on_completion").await;
    s.sealed_ruling(&id, JUDGE, json!({ "outcome": "payer", "fee": "payee", "reasoning": "not delivered" }));
    let e = s.look2(&id).await;
    assert_eq!(e.state, "failed");
    assert_eq!(s.my_entry(&id, "failed"), Some(json!({ "v": 2, "id": id })));
    s.chain.set(20 + GRACE_SECS + 1);
    let e = s.look2(&id).await;
    assert_eq!(e.state, "unpaid");
    assert_eq!(
        s.my_entry(&id, "unpaid"),
        Some(json!({ "v": 2, "id": id, "debtor": BOB_PERSON, "creditor": JUDGE, "value_band": "lt10", "currency": "USD", "ruled": true }))
    );
    let debt = s.attestations().into_iter().find(|a| a.1 == "agreement:debt").unwrap();
    assert_eq!((debt.0.as_str(), debt.2["role"].as_str(), debt.2["open"].as_bool()), (BOB, Some("payee"), Some(true)));
    // Bob may still sell; his earnings pay the debt first.
    let sale = s.deal("d6");
    s.approved(&sale).await;
    s.ev_at(GRACE_SECS + 100, &sale.id, "ev_d", BOB, "delivery");
    s.ev_at(GRACE_SECS + 110, &sale.id, "ev_a", ALICE, "acknowledgement");
    s.look2(&sale.id).await;
    let e = s.deal_row(&id);
    assert_eq!(e.state, "settled");
    assert_eq!((s.bal(BOB_PERSON), s.bal(JUDGE)), (5_000 - 500, 500));
    assert_eq!(s.my_entry(&id, "paid").unwrap()["late"], true);
    assert!(s.my_entry(&id, "settled").is_some());
    assert!(s.attestations().iter().any(|a| a.1 == "agreement:debt" && a.2["open"] == false));
}

#[tokio::test]
async fn a_dispute_still_open_a_day_before_the_hold_runs_out_captures_it() {
    let s = setup();
    let id = disputed(&s, "h1", "held").await;
    let expires = s.deal_row(&id).hold_expires_at.unwrap();
    s.chain.set(expires - T0 - DAY - 1);
    s.look2(&id).await;
    assert_eq!(s.bal(ALICE_PERSON), 100_000, "not yet");
    s.chain.set(expires - T0 - DAY);
    let e = s.look2(&id).await;
    assert_eq!((e.captured_minor, e.hold_active), (5_600, false));
    assert_eq!(s.bal(ALICE_PERSON), 100_000 - 5_600);
    assert_eq!(s.bal(BOB_PERSON), 0, "nobody is paid until the ruling");
    // A ruling for the buyer refunds it, less the fee the buyer bears.
    s.sealed_ruling(&id, JUDGE, json!({ "outcome": "payer", "fee": "payer", "reasoning": "x" }));
    let e = s.look2(&id).await;
    assert_eq!(e.state, "refunded");
    assert_eq!(s.my_entry(&id, "refunded"), Some(json!({ "v": 2, "id": id })));
    assert_eq!((s.bal(ALICE_PERSON), s.bal(JUDGE), e.captured_minor), (100_000 - 500, 500, 0));

    // For the payee, the capture pays and the rest goes back.
    let s = setup();
    let id = disputed(&s, "h2", "held").await;
    let expires = s.deal_row(&id).hold_expires_at.unwrap();
    s.chain.set(expires - T0 - 100);
    s.look2(&id).await;
    s.sealed_ruling(&id, JUDGE, json!({ "outcome": "payee", "fee": "payee", "reasoning": "x" }));
    let e = s.look2(&id).await;
    assert_eq!(e.state, "paid");
    assert_eq!((s.bal(ALICE_PERSON), s.bal(BOB_PERSON), s.bal(JUDGE)), (100_000 - 5_100, 4_500, 500));
}

#[tokio::test]
async fn the_card_fee_comes_out_of_the_payee_and_is_owed_after_a_refund() {
    let mut s = setup();
    s.card_fee = (30, 290);
    let d = s.deal("f1");
    s.approved(&d).await;
    s.ev_at(10, &d.id, "ev_d", BOB, "delivery");
    s.ev_at(20, &d.id, "ev_a", ALICE, "acknowledgement");
    s.look2(&d.id).await;
    // 0.30 + 2.9% of 50.00 = 1.75.
    assert_eq!((s.bal(BOB_PERSON), s.bal("paymaster"), s.bal(ALICE_PERSON)), (5_000 - 175, 50 + 175, 100_000 - 5_100));

    // A captured payment refunded: the payee owes the card fee on it.
    let mut s = setup();
    s.card_fee = (30, 290);
    let id = disputed(&s, "f2", "held").await;
    let expires = s.deal_row(&id).hold_expires_at.unwrap();
    s.chain.set(expires - T0 - 100);
    s.look2(&id).await;
    s.sealed_ruling(&id, JUDGE, json!({ "outcome": "payer", "fee": "payer", "reasoning": "x" }));
    let e = s.look2(&id).await;
    assert_eq!(e.state, "failed", "Bob has nothing to pay the card fee with");
    let owed: i64 = s.db.with(|c| Ok(charges(c, &id)?)).unwrap().iter().filter(|c| c.side == "payee").map(|c| c.amount_minor).sum();
    assert_eq!(owed, 30 + 163, "0.30 + 2.9% of 56.00, rounded up");
    assert!(s.my_entry(&id, "refunded").is_some());
}

// ---------------------------------------------------------------------------
// Failed charges and debts.

/// A deal Bob pays for, with 1.00 in his account, accepted: the charge fails.
async fn failed_purchase(s: &Setup, tag: &str) -> (String, String) {
    s.credit(BOB_PERSON, 100);
    let bobs = s.grant_of(BOB_PERSON, vec![charge_scope("1000.00", None), ScopeEntry::Bare(FUND_SCOPE.into()), ScopeEntry::Bare(READ_SCOPE.into())], 5);
    let d = s.deal_on(money2(tag, "50.00", "on_completion", SCHED), true);
    s.approve_as(&bobs, &d).await.unwrap();
    s.ev_at(10, &d.id, "ev_d", ALICE, "delivery");
    s.ev_at(20, &d.id, "ev_a", BOB, "acknowledgement");
    let e = s.look2(&d.id).await;
    assert_eq!(e.state, "failed");
    assert_eq!(s.my_entry(&d.id, "failed"), Some(json!({ "v": 2, "id": d.id })));
    (d.id, bobs)
}

#[tokio::test]
async fn a_failed_charge_is_retried_when_the_account_is_funded() {
    let s = setup();
    let (id, bobs) = failed_purchase(&s, "p1").await;
    let st = s.status_of(&bobs).await.unwrap();
    assert_eq!(st["balance"], "1.00");
    assert_eq!(st["needs"], json!([{ "kind": "add_funds", "detail": st["needs"][0]["detail"], "amount": "51.00", "agreement": id, "deadline": T0 + 20 + GRACE_SECS }]));
    // The timer alone cannot pay it.
    tick(&s.cx()).await;
    assert_eq!(s.deal_row(&id).state, "failed");
    let last = Mutex::new(HashMap::new());
    let (account, _) = crate::accounts::fund(&s.verify, &s.db, &funding(&last), &bobs, "60.00").await.unwrap();
    retry_accounts(&s.cx(), vec![account], T0 + 100).await;
    let e = s.deal_row(&id);
    assert_eq!(e.state, "paid");
    assert_eq!(s.my_entry(&id, "paid"), Some(json!({ "v": 2, "id": id, "accepted": "acknowledged", "late": true, "value_band": "10-100", "currency": "USD" })));
    assert!(s.my_entry(&id, "settled").is_none(), "it never became a debt");
    assert_eq!((s.bal(BOB_PERSON), s.bal(ALICE_PERSON)), (6_100 - 5_100, 100_000 + 5_000));
    assert_eq!(s.status_of(&bobs).await.unwrap()["needs"], json!([]));
}

#[tokio::test]
async fn seven_days_after_failing_it_is_a_debt_until_paid() {
    let s = setup();
    let (id, bobs) = failed_purchase(&s, "p2").await;
    s.chain.set(20 + GRACE_SECS);
    assert_eq!(s.look2(&id).await.state, "failed", "seven days exactly");
    s.chain.set(21 + GRACE_SECS);
    tick(&s.cx()).await;
    assert_eq!(s.deal_row(&id).state, "unpaid");
    assert_eq!(
        s.my_entry(&id, "unpaid"),
        Some(json!({ "v": 2, "id": id, "debtor": BOB_PERSON, "creditor": ALICE_PERSON, "value_band": "10-100", "currency": "USD", "ruled": false }))
    );
    let st = s.status_of(&bobs).await.unwrap();
    assert_eq!((st["needs"][0]["kind"].as_str(), st["can_pay"].as_bool()), (Some("debt"), Some(false)));

    // While it is open Bob is approved for nothing he pays.
    let next = s.deal_on(money2("p3", "5.00", "on_completion", SCHED), true);
    assert_eq!(s.refusal(&bobs, &next).await, "open_debt");

    let last = Mutex::new(HashMap::new());
    let (account, _) = crate::accounts::fund(&s.verify, &s.db, &funding(&last), &bobs, "100.00").await.unwrap();
    retry_accounts(&s.cx(), vec![account], T0 + 22 + GRACE_SECS).await;
    let e = s.deal_row(&id);
    assert_eq!(e.state, "settled");
    assert_eq!(s.my_entry(&id, "paid").unwrap()["late"], true);
    assert_eq!(s.my_entry(&id, "settled"), Some(json!({ "v": 2, "id": id })));
    let debts: Vec<_> = s.attestations().into_iter().filter(|a| a.1 == "agreement:debt").collect();
    assert_eq!(debts.iter().map(|a| (a.0.as_str(), a.2["open"].as_bool().unwrap())).collect::<Vec<_>>(), vec![(BOB, true), (BOB, false)]);
    assert!(s.attestations().iter().any(|a| a.1 == "agreement:settled" && a.2["role"] == "payer"));
    s.approve_as(&bobs, &next).await.unwrap();
}

// ---------------------------------------------------------------------------
// Limits.

#[tokio::test]
async fn the_deal_limit_grows_with_deals_done_and_the_lower_side_decides() {
    let s = setup();
    let lim = |who: &str| s.db.with(|c| Ok(deal_limit(c, who, 10_000)?)).unwrap();
    assert_eq!((lim(ALICE_PERSON), lim(BOB_PERSON)), (10_000, 10_000));
    let d = s.deal("l1");
    s.approved(&d).await;
    s.ev_at(10, &d.id, "ev_d", BOB, "delivery");
    s.ev_at(20, &d.id, "ev_a", ALICE, "acknowledgement");
    s.look2(&d.id).await;
    assert_eq!((lim(ALICE_PERSON), lim(BOB_PERSON), lim(FUND)), (20_000, 20_000, 10_000));
    s.approved(&s.deal_on(money2("l2", "200.00", "on_completion", SCHED), false)).await;
    assert_eq!(s.refusal(&s.charge_grant(), &s.deal_on(money2("l3", "200.01", "on_completion", SCHED), false)).await, "over_deal_limit");
    // At most 100 × base.
    s.db.with(|c| {
        for i in 0..150 {
            let id = format!("x{i}");
            c.execute("INSERT INTO deals(id, state, payer, payee, payer_account, payee_account, manager, adjudicator, price_minor, paymaster_fee_minor, adjudicator_fee_minor, contribution, currency, deliver_secs, review_secs, max_revisions, held, hold_minor, approved_at, approved_time, charged_price_minor)
                       VALUES(?1,'paid','a','b','big@x.test','other@x.test','m','j',1,0,0,'null','USD',1,1,0,0,1,0,0,1)", params![id])?;
            c.execute("INSERT INTO deal_charges(id, deal, side, debtor, creditor, amount_minor, payouts, paid_time) VALUES(?1, ?2, 'payer', 'big@x.test', 'other@x.test', 1, '[]', 1)", params![format!("{id}:payer"), id])?;
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(lim("big@x.test"), 1_000_000);
}

#[tokio::test]
async fn the_ceiling_counts_open_deals_and_what_was_charged_in_the_window() {
    let s = setup();
    let grant = s.grant_of(ALICE_PERSON, vec![charge_scope("120.00", Some("P30D")), ScopeEntry::Bare(READ_SCOPE.into())], 6);
    let a = s.deal("g1");
    s.approve_as(&grant, &a).await.unwrap();
    let b = s.deal("g2");
    s.approve_as(&grant, &b).await.unwrap();
    let used = |st: &Value| st["ceiling"]["used"].as_str().unwrap().to_string();
    assert_eq!(used(&s.status_of(&grant).await.unwrap()), "112.00", "two holds of 56.00");
    assert_eq!(s.refusal(&grant, &s.deal("g3")).await, "over_ceiling");
    // One is charged (51.00), the other ends undelivered: room again.
    s.ev_at(10, &a.id, "ev_d", BOB, "delivery");
    s.ev_at(20, &a.id, "ev_a", ALICE, "acknowledgement");
    s.look2(&a.id).await;
    s.chain.set(HOUR + 1);
    assert_eq!(s.look2(&b.id).await.state, "ended");
    let st = s.status_of(&grant).await.unwrap();
    assert_eq!((used(&st), st["ceiling"]["resets_at"].as_i64()), ("51.00".to_string(), Some(T0 + 30 * DAY)));
    s.approve_as(&grant, &s.deal("g4")).await.unwrap();
    // The next window forgets the charge, not the open deal.
    s.chain.set(30 * DAY);
    assert_eq!(used(&s.status_of(&grant).await.unwrap()), "56.00");
}

#[tokio::test]
async fn a_charge_grant_that_names_no_amount_is_held_to_the_internal_cap() {
    let s = setup();
    let grant = s.grant_of(ALICE_PERSON, vec![ScopeEntry::Bare(CHARGE_SCOPE.into())], 12);
    let st = s.status_of(&grant).await.unwrap();
    assert_eq!(st["ceiling"]["amount"], "200.00");
    assert_eq!(st["ceiling"]["window"], "P1M");
    assert_eq!(st["ceiling"]["internal"], true);
    // Holds of 56.00 each: three fit under 200.00, a fourth does not.
    for tag in ["n1", "n2", "n3"] {
        s.approve_as(&grant, &s.deal(tag)).await.unwrap_or_else(|e| panic!("approve {tag}: {} {:?}", e.error, e.detail));
    }
    assert_eq!(s.refusal(&grant, &s.deal("n4")).await, "over_ceiling");
}

// ---------------------------------------------------------------------------
// Status and funding.

#[tokio::test]
async fn status_and_funding_follow_the_scopes() {
    let s = setup();
    let read = s.grant_of(ALICE_PERSON, vec![ScopeEntry::Bare(READ_SCOPE.into())], 7);
    assert_eq!(s.status_of(&read).await.unwrap(), json!({ "balance": "1000.00", "currency": "USD", "can_pay": true, "needs": [], "ceiling": null }));
    let charge = s.grant_of(ALICE_PERSON, vec![charge_scope("100.00", None)], 8);
    let st = s.status_of(&charge).await.unwrap();
    assert_eq!((st["balance"].clone(), st["ceiling"].clone()), (Value::Null, json!({ "amount": "100.00", "currency": "USD", "window": null, "used": "0.00", "resets_at": null, "internal": false })));
    for scopes in [vec![ScopeEntry::Bare(SETUP_SCOPE.into())], vec![commit_scope("100.00", None)], vec![ScopeEntry::Bare(FUND_SCOPE.into())]] {
        assert_eq!(s.status_of(&s.grant_of(ALICE_PERSON, scopes, 9)).await.err().unwrap().error, "no_grant");
    }
    // An account signed in as itself sees its own; one never funded has a need.
    let own = presentation(&s.issuer, "carol@z.test", "carol@z.test", vec![ScopeEntry::Bare("login".into())], 10);
    let st = s.status_of(&own).await.unwrap();
    assert_eq!((st["balance"].as_str(), st["can_pay"].as_bool(), st["needs"][0]["kind"].as_str()), (Some("0.00"), Some(false), Some("add_funds")));

    let last = Mutex::new(HashMap::new());
    let fund = |p: String, amount: &'static str| {
        let last = &last;
        let s = &s;
        async move { crate::accounts::fund(&s.verify, &s.db, &funding(last), &p, amount).await }
    };
    assert_eq!(fund(read.clone(), "10.00").await.err().unwrap().error, "no_grant");
    let carol = s.grant_of("carol@z.test", vec![ScopeEntry::Bare(FUND_SCOPE.into())], 11);
    assert_eq!(fund(carol.clone(), "500.01").await.err().unwrap().error, "amount_out_of_range");
    assert_eq!(fund(carol.clone(), "25.00").await.unwrap(), ("carol@z.test".to_string(), 2_500));
    assert_eq!(fund(carol.clone(), "25.00").await.err().unwrap().error, "rate_limited");
    assert_eq!(s.status_of(&own).await.unwrap()["can_pay"], true);
    let off = Mutex::new(HashMap::new());
    let tc = crate::accounts::TestCredit { on: false, ..funding(&off) };
    assert_eq!(crate::accounts::fund(&s.verify, &s.db, &tc, &carol, "1.00").await.err().unwrap().error, "test_credit_disabled");
}

#[tokio::test]
async fn old_escrow_rows_keep_settling_beside_new_deals() {
    let s = setup();
    let id = s.committed("e1").await;
    s.evidence(&id, "ev_a", ALICE, "acknowledgement");
    assert_eq!(s.look(&id).await.state, "settled");
    assert!(s.db.with(|c| Ok(get(c, &id)?)).unwrap().is_none());
}

/// Approval on preconfirmed entries: the record's node has accepted the
/// acceptance and promised to land it. The approval is given at once; it
/// becomes an ordinary approval when the acceptance lands, and the deal ends
/// (nothing charged, the hold let go) if it never does.
#[tokio::test]
async fn an_approval_on_a_preconfirmed_acceptance_holds_only_if_it_lands() {
    let s = setup();
    let pending_deal = |tag: &str, payment: &str, expires: i64| {
        let money = money2(tag, "50.00", payment, SCHED);
        let mut p = proposal2(&money, false);
        p["expires_at"] = json!(expires);
        let id = record::agreement_id(&p);
        s.chain.put_for(&record::writer_path(&id, ALICE), "proposal", ALICE, ALICE_PERSON, p);
        s.chain.push(&record::writer_path(&id, BOB), "acceptance", BOB, Some(BOB_PERSON), json!({ "v": 1, "id": id }), false);
        D { id, money }
    };
    let provisional = |id: &str| s.db.with(|c| Ok(c.query_row("SELECT COUNT(*) FROM provisional_approvals WHERE deal=?1", params![id], |r| r.get::<_, i64>(0))?)).unwrap();

    // It lands: an ordinary approval from then on.
    let d = pending_deal("pc1", "on_completion", T0 + 100 * DAY);
    s.approved(&d).await;
    assert!(s.my_entry(&d.id, "approved").is_some(), "the approved entry is written at once");
    assert_eq!(provisional(&d.id), 1);
    assert_eq!(s.look2(&d.id).await.state, "approved", "nothing moves while it lands");
    s.chain.remove(&record::writer_path(&d.id, BOB), "acceptance");
    s.chain.put_for(&record::writer_path(&d.id, BOB), "acceptance", BOB, BOB_PERSON, json!({ "v": 1, "id": d.id }));
    assert_eq!(s.look2(&d.id).await.state, "approved");
    assert_eq!(provisional(&d.id), 0, "landed: an ordinary approval");

    // It never lands: past the landing window the deal ends and the hold goes.
    let h = pending_deal("pc2", "held", T0 + 100 * DAY);
    s.approved(&h).await;
    let avail = || s.db.with(|c| Ok(available(c, ALICE_PERSON)?)).unwrap();
    assert!(avail() < 100_000, "held");
    s.chain.advance(crate::agreements::LAND_WITHIN_SECS - 1);
    assert_eq!(s.look2(&h.id).await.state, "approved", "still inside the window");
    s.chain.advance(2);
    assert_eq!(s.look2(&h.id).await.state, "ended");
    assert_eq!(avail(), 100_000, "the hold is let go");
    assert_eq!(provisional(&h.id), 0);

    // A proposal that expires inside the landing window is not approved on a promise.
    let soon = pending_deal("pc3", "on_completion", T0 + crate::agreements::LAND_WITHIN_SECS);
    assert_eq!(s.refusal(&s.charge_grant(), &soon).await, "no_contract");
}
