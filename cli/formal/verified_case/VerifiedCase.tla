---------------------------- MODULE VerifiedCase ----------------------------
EXTENDS Naturals, TLC

CONSTANT Mutation
VARIABLES hasCase, stage, route, sends, status, ack, outcome
vars == <<hasCase, stage, route, sends, status, ack, outcome>>

Init ==
  /\ hasCase \in BOOLEAN
  /\ stage = "ready" /\ route = "none" /\ sends = 0
  /\ status = 0 /\ ack = "none" /\ outcome = "pending"

\* run_coding_jobs_create selects the route and calls one client method.
Submit ==
  /\ stage = "ready"
  /\ route' = IF hasCase
                THEN IF Mutation = "wrong_case_route" THEN "legacy" ELSE "verified"
                ELSE IF Mutation = "wrong_legacy_route" THEN "verified" ELSE "legacy"
  /\ sends' = 1 /\ stage' = "sent"
  /\ UNCHANGED <<hasCase, status, ack, outcome>>

\* post_accepted_once_no_redirect handles one response. Mutations model a
\* redirect, a 401 replay, or accepting a malformed success acknowledgement.
Respond ==
  /\ stage = "sent"
  /\ \E s \in {200, 202, 307, 401, 404, 405, 503},
         a \in {"expected", "missing", "other"}:
       /\ status' = s /\ ack' = a
       /\ route' = IF hasCase /\ s = 307 /\ Mutation = "follow_redirect"
                      THEN "legacy" ELSE route
       /\ sends' = IF hasCase /\ ((s = 307 /\ Mutation = "follow_redirect")
                                \/ (s = 401 /\ Mutation = "retry_401"))
                      THEN 2 ELSE sends
       /\ outcome' = IF ~hasCase
                        \/ ((s = 202 \/ (Mutation = "accept_200" /\ s = 200))
                            /\ (a = "expected" \/ Mutation = "accept_bad_ack"))
                        THEN "success" ELSE "error"
  /\ stage' = "done"
  /\ UNCHANGED hasCase

Next == Submit \/ Respond
Spec == Init /\ [][Next]_vars

CaseRoute == ~hasCase \/ sends = 0 \/ route = "verified"
LegacyRoute == hasCase \/ sends = 0 \/ route = "legacy"
CaseAtMostOnce == ~hasCase \/ sends <= 1
CaseSuccessAcknowledged == ~hasCase \/ outcome # "success" \/
  (status = 202 /\ ack = "expected")
=============================================================================
