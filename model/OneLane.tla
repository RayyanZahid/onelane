------------------------------ MODULE OneLane ------------------------------
(***************************************************************************)
(* onelane's landing queue: sessions commit in a worktree and submit; one  *)
(* lander at a time replays, gates, advances trunk and records; something  *)
(* removes worktrees.                                                      *)
(*                                                                         *)
(* A commit is a work unit <<s, k>>: the k-th commit of session s. A land  *)
(* by replay makes a new git commit that carries the same unit, so whether *)
(* a unit "is on trunk" (what is true) and whether onelane can tell (what  *)
(* Proven says) are kept apart on purpose.                                 *)
(*                                                                         *)
(* Faults is the empty set for the design that holds. Each name in         *)
(* AllFaults breaks it in one way. Those in CodeToday are what 0.7.1 does, *)
(* so their runs show which rule the code breaks and how.                  *)
(***************************************************************************)
EXTENDS Naturals, Sequences, FiniteSets, TLC

CONSTANTS Sessions, Procs, MaxCommits, MaxEntries, MaxPerson, MaxTries, Faults

CodeToday ==
  {"LateShortcut",    \* the submitter marks an already queued entry landed, without the lock
   "EditInGap"}       \* an uncommitted edit can fall between the removal check and the delete
\* Earlier versions did these. 0.7.1 does not.
CodeBefore ==
  {"OvertakenBounce", \* an older entry can bounce although a newer one carried its commits to trunk
   "OrphanMerge",     \* a lander moves trunk while a dead lander's git merge still runs
   "NaiveReplay",     \* 0.4.0: replay from the merge base, with no landing record at all
   "LateProof",       \* replay from the merge base, and ask for proof only on a conflict
   "ProofByHead",     \* a record proves its own commit, not the ones before it
   "EqualityCheck",   \* a merge succeeded only if trunk still equals the candidate
   "UnrefUnsaved",    \* a failed save of "landed" still deletes the wip ref
   "BlindBounce",     \* the last failed try bounces without asking whether it landed
   "StaleDaemon",     \* a dead daemon's reused pid keeps every other lander away
   "CommitInGap"}     \* a commit can fall between the removal check and the delete
Planted ==
  {"RemoveUnchecked", "UnknownIsYes", "BranchOnly", "UnrefFirst", "UnrefEarly",
   "NoLock", "NoCAS", "SkipGate", "AdvanceUnjournaled", "JournalLastOnly",
   "RecordBeforeAdvance", "BounceOnCrash"}
AllFaults == CodeToday \cup CodeBefore \cup Planted
ASSUME Faults \subseteq AllFaults
F(x) == x \in Faults
FromMergeBase == F("NaiveReplay") \/ F("LateProof")

None == "none"
Person == "person"
Commits == 1..MaxCommits
Entries == 1..MaxEntries
EntStates == {"none", "empty", "queued", "landed", "bounced"}
Pcs == {"idle", "locked", "cand", "gated", "journaled", "merging", "merged",
        "recL", "unref", "recB", "recD"}
SubPcs == {"idle", "created", "refd", "saved", "unref"}
RmPcs == {"no", "yes", "unknown"}

VARIABLES
  trunk,   \* every commit on trunk, in order
  hd,      \* commits each session has made; its worktree's HEAD is the last one
  br,      \* commits its branch s/<sid> holds. Fewer than hd after a detached commit
  brEx,    \* the branch exists
  wt,      \* the worktree exists
  dirty,   \* the worktree holds an uncommitted edit
  wip,     \* wip/<sid>/<n>: the commit it points at, 0 when there is no ref
  ent,     \* the queue entry files
  sub,     \* each session's submitting process
  rm,      \* each worktree's remover: what its landed check answered
  lander,  \* each lander process's memory, lost when it crashes
  lock,    \* who holds lander.lock
  orphan,  \* the git merge a dead lander left running
  blocked, \* a stale daemon.json names a live pid (fault only)
  calm     \* crashes and failed writes have stopped (used by liveness only)

vars == <<trunk, hd, br, brEx, wt, dirty, wip, ent, sub, rm, lander, lock, orphan, blocked, calm>>
sess == <<hd, br, brEx, wt, dirty, rm>>
misc == <<blocked, calm>>

Idle == [pc |-> "idle", s |-> None, n |-> 0, old |-> 0, add |-> <<>>]
NoSub == [pc |-> "idle", n |-> 0, k |-> 0]
NoEnt == [st |-> "none", k |-> 0, tries |-> 0, j |-> {}]
Unit(s, k, n, ff) == [s |-> s, k |-> k, n |-> n, ff |-> ff, gated |-> FALSE]
PersonCommit == [s |-> Person, k |-> 0, n |-> 0, ff |-> FALSE, gated |-> TRUE]

Init ==
  /\ trunk = <<>>
  /\ hd = [s \in Sessions |-> 0] /\ br = [s \in Sessions |-> 0]
  /\ brEx = [s \in Sessions |-> TRUE] /\ wt = [s \in Sessions |-> TRUE]
  /\ dirty = [s \in Sessions |-> FALSE]
  /\ wip = [s \in Sessions |-> [n \in Entries |-> 0]]
  /\ ent = [s \in Sessions |-> [n \in Entries |-> NoEnt]]
  /\ sub = [s \in Sessions |-> NoSub]
  /\ rm = [s \in Sessions |-> "no"]
  /\ lander = [p \in Procs |-> Idle]
  /\ lock = None /\ orphan = Idle /\ blocked = FALSE /\ calm = FALSE

----------------------------------------------------------------------------
(* What is true, and what onelane can tell *)

OnTrunk(s, k) == \E i \in DOMAIN trunk : trunk[i].s = s /\ trunk[i].k = k
AllOnTrunk(s, k) == \A i \in 1..k : OnTrunk(s, i)
\* The head itself is an ancestor of trunk: it landed by fast-forward.
IsAncestor(s, k) == \E i \in DOMAIN trunk : trunk[i].s = s /\ trunk[i].k = k /\ trunk[i].ff

\* A candidate of this entry that was written into the entry before trunk
\* moved, and is on trunk. `old` names the candidate: built on that trunk.
JournalLanded(s, n) ==
  \E o \in ent[s][n].j : Len(trunk) > o /\ trunk[o+1].s = s /\ trunk[o+1].n = n

Proven(s, k) ==
  \/ k = 0
  \/ \E i \in DOMAIN trunk : trunk[i].s = s /\ trunk[i].k >= k /\ trunk[i].ff
  \/ \E n \in Entries : (IF F("ProofByHead") THEN ent[s][n].k = k ELSE ent[s][n].k >= k)
                        /\ (ent[s][n].st = "landed" \/ JournalLanded(s, n))

\* What the lander asked in 0.7.0 before it bounced: did this very commit land? It did not ask
\* whether a newer entry carried the commit.
ProvenAlone(s, k) ==
  \/ \E i \in DOMAIN trunk : trunk[i].s = s /\ trunk[i].k >= k /\ trunk[i].ff
  \/ \E n \in Entries : ent[s][n].k = k /\ (ent[s][n].st = "landed" \/ JournalLanded(s, n))
ProvenToBounce(s, k) == IF F("OvertakenBounce") THEN ProvenAlone(s, k) ELSE Proven(s, k)

Max(S) == CHOOSE x \in S : \A y \in S : x >= y
ProvenUpTo(s, k) == Max({i \in 0..k : Proven(s, i)})

\* Some ref, worktree or trunk still reaches the commit, so git cannot drop it.
Held(s, k) ==
  \/ wt[s] /\ hd[s] >= k
  \/ brEx[s] /\ br[s] >= k
  \/ \E n \in Entries : wip[s][n] >= k
  \/ \E i \in DOMAIN trunk : trunk[i].s = s /\ trunk[i].k >= k /\ trunk[i].ff

----------------------------------------------------------------------------
(* Sessions *)

Edit(s) ==
  /\ wt[s] /\ ~dirty[s] /\ hd[s] < MaxCommits
  /\ rm[s] = "no" \/ F("EditInGap")
  /\ dirty' = [dirty EXCEPT ![s] = TRUE]
  /\ UNCHANGED <<trunk, hd, br, brEx, wt, wip, ent, sub, rm, lander, lock, orphan, misc>>

CanCommit(s) == wt[s] /\ (dirty[s] \/ (F("CommitInGap") /\ hd[s] < MaxCommits))
                /\ (rm[s] = "no" \/ F("CommitInGap"))

CommitOnBranch(s) ==
  /\ CanCommit(s) /\ hd[s] = br[s]
  /\ hd' = [hd EXCEPT ![s] = @ + 1] /\ br' = [br EXCEPT ![s] = @ + 1]
  /\ dirty' = [dirty EXCEPT ![s] = FALSE]
  /\ UNCHANGED <<trunk, brEx, wt, wip, ent, sub, rm, lander, lock, orphan, misc>>

\* HEAD is detached, so the branch does not move.
CommitDetached(s) ==
  /\ CanCommit(s)
  /\ hd' = [hd EXCEPT ![s] = @ + 1]
  /\ dirty' = [dirty EXCEPT ![s] = FALSE]
  /\ UNCHANGED <<trunk, br, brEx, wt, wip, ent, sub, rm, lander, lock, orphan, misc>>

PersonCommits ==
  /\ Cardinality({i \in DOMAIN trunk : trunk[i].s = Person}) < MaxPerson
  /\ trunk' = Append(trunk, PersonCommit)
  /\ UNCHANGED <<sess, wip, ent, sub, lander, lock, orphan, misc>>

----------------------------------------------------------------------------
(* Submitting: create_entry and submit. No lander lock is held here. *)

SubCreate(s) ==
  /\ sub[s].pc = "idle" /\ wt[s] /\ hd[s] > 0
  /\ ~\E n \in Entries : ent[s][n].st = "queued" /\ ent[s][n].k = hd[s]
  /\ \E n \in Entries :
       /\ ent[s][n].st = "none" /\ \A i \in 1..(n-1) : ent[s][i].st /= "none"
       /\ ent' = [ent EXCEPT ![s][n].st = "empty"]
       /\ sub' = [sub EXCEPT ![s] = [pc |-> "created", n |-> n, k |-> hd[s]]]
  /\ UNCHANGED <<trunk, sess, wip, lander, lock, orphan, misc>>

SubRef(s) ==
  /\ sub[s].pc = "created"
  /\ wip' = [wip EXCEPT ![s][sub[s].n] = sub[s].k]
  /\ sub' = [sub EXCEPT ![s].pc = "refd"]
  /\ UNCHANGED <<trunk, sess, ent, lander, lock, orphan, misc>>

SubSave(s) ==
  /\ sub[s].pc = "refd"
  /\ ent' = [ent EXCEPT ![s][sub[s].n] = [NoEnt EXCEPT !.st = "queued", !.k = sub[s].k]]
  /\ sub' = [sub EXCEPT ![s] = IF F("LateShortcut") THEN [@ EXCEPT !.pc = "saved"] ELSE NoSub]
  /\ UNCHANGED <<trunk, sess, wip, lander, lock, orphan, misc>>

\* A head that is already on trunk is recorded as landed by the submitter. It
\* is never queued first, so no lander can be working on it at the same time.
SubShortcut(s) ==
  /\ sub[s].pc = IF F("LateShortcut") THEN "saved" ELSE "refd"
  /\ IsAncestor(s, sub[s].k)
  /\ ent' = [ent EXCEPT ![s][sub[s].n] = [@ EXCEPT !.st = "landed", !.k = sub[s].k]]
  /\ sub' = [sub EXCEPT ![s].pc = "unref"]
  /\ UNCHANGED <<trunk, sess, wip, lander, lock, orphan, misc>>

SubUnref(s) ==
  /\ sub[s].pc = "unref"
  /\ wip' = [wip EXCEPT ![s][sub[s].n] = 0]
  /\ sub' = [sub EXCEPT ![s] = NoSub]
  /\ UNCHANGED <<trunk, sess, ent, lander, lock, orphan, misc>>

SubDone(s) ==
  /\ sub[s].pc = "saved" /\ ~IsAncestor(s, sub[s].k)
  /\ sub' = [sub EXCEPT ![s] = NoSub]
  /\ UNCHANGED <<trunk, sess, wip, ent, lander, lock, orphan, misc>>

\* A crash, or a failed write, at any point. An "empty" entry file is left behind.
SubCrash(s) ==
  /\ ~calm /\ sub[s].pc /= "idle"
  /\ sub' = [sub EXCEPT ![s] = NoSub]
  /\ UNCHANGED <<trunk, sess, wip, ent, lander, lock, orphan, misc>>

----------------------------------------------------------------------------
(* The lander *)

L(p) == lander[p]
E(p) == ent[L(p).s][L(p).n]
Goto(p, pc) == lander' = [lander EXCEPT ![p].pc = pc]
Release(p) == /\ lander' = [lander EXCEPT ![p] = Idle]
              /\ lock' = IF lock = p THEN None ELSE lock
Queued(s, n) == ent[s][n].st = "queued"

Take(p) ==
  /\ L(p).pc = "idle" /\ ~blocked
  /\ lock = None \/ F("NoLock")
  /\ \E s \in Sessions, n \in Entries : Queued(s, n)
  /\ lock' = p /\ Goto(p, "locked")
  /\ UNCHANGED <<trunk, sess, wip, ent, sub, orphan, misc>>

\* Trunk is read once here. The decision is worked out from immutable commits,
\* so replaying is one step and its result is acted on later.
Pick(p, pc, s, n, add) ==
  lander' = [lander EXCEPT ![p] = [pc |-> pc, s |-> s, n |-> n, old |-> Len(trunk), add |-> add]]

Choose(p, s, n) == L(p).pc = "locked" /\ Queued(s, n)

\* The submitted commit no longer exists. Nothing holds it, so git may have
\* dropped it. This test comes first, as in land_group.
DecideGone(p, s, n) ==
  /\ Choose(p, s, n) /\ ~Held(s, ent[s][n].k)
  /\ Pick(p, "recB", s, n, <<>>)
  /\ UNCHANGED <<trunk, sess, wip, ent, sub, lock, orphan, misc>>

Known(s, n) == IF FromMergeBase THEN IsAncestor(s, ent[s][n].k) ELSE Proven(s, ent[s][n].k)

DecideOnTrunk(p, s, n) ==
  /\ Choose(p, s, n)
  /\ \/ Known(s, n)
     \/ FromMergeBase /\ AllOnTrunk(s, ent[s][n].k) \* the replay made nothing new
     \/ F("LateProof") /\ Proven(s, ent[s][n].k)    \* it conflicted, then proof was found
  /\ Pick(p, "recL", s, n, <<>>)
  /\ UNCHANGED <<trunk, sess, wip, ent, sub, lock, orphan, misc>>

\* The commit is on trunk, and something after its last copy may have undone it.
Stale(s, k) == /\ OnTrunk(s, k) /\ ~(trunk[Len(trunk)].s = s /\ trunk[Len(trunk)].k = k)

\* 0.7.0: a newer entry landed this commit too. Replaying it alone conflicts with what came after.
DecideOvertaken(p, s, n) ==
  /\ F("OvertakenBounce") /\ Choose(p, s, n)
  /\ Known(s, n) /\ ~ProvenAlone(s, ent[s][n].k)
  /\ Pick(p, "recB", s, n, <<>>)
  /\ UNCHANGED <<trunk, sess, wip, ent, sub, lock, orphan, misc>>

DecideConflict(p, s, n) ==
  /\ Choose(p, s, n) /\ ~Known(s, n)
  /\ ~(F("LateProof") /\ Proven(s, ent[s][n].k))
  /\ LET k == ent[s][n].k IN
     IF FromMergeBase
     THEN \/ \E i \in 1..k : Stale(s, i)
          \/ ~AllOnTrunk(s, k) /\ trunk /= <<>>
     ELSE trunk /= <<>>
  /\ Pick(p, "recB", s, n, <<>>)
  /\ UNCHANGED <<trunk, sess, wip, ent, sub, lock, orphan, misc>>

Seqn(s, n, ks, ff) ==  \* the commits in ks, in order
  LET RECURSIVE B(_) B(i) == IF i = 0 THEN <<>>
                            ELSE IF i \in ks THEN Append(B(i-1), Unit(s, i, n, ff)) ELSE B(i-1)
  IN B(MaxCommits)

DecideCandidate(p, s, n) ==
  /\ Choose(p, s, n) /\ ~Known(s, n)
  /\ LET k == ent[s][n].k
         fresh == IF FromMergeBase THEN {i \in 1..k : ~OnTrunk(s, i)}
                  ELSE (ProvenUpTo(s, k) + 1)..k
         \* Replaying a landed commit puts it on trunk again when something undid it.
         again == IF FromMergeBase THEN {i \in 1..k : Stale(s, i)} ELSE {}
     IN \E more \in {{}, again} : \E ff \in BOOLEAN :
          /\ fresh \cup more /= {}
          \* A fast-forward keeps the session's own commits. It is possible only
          \* when nothing but this session's own fast-forwards is on trunk.
          /\ ff => \A i \in DOMAIN trunk : trunk[i].s = s /\ trunk[i].ff
          /\ Pick(p, IF F("SkipGate") THEN "gated" ELSE "cand", s, n, Seqn(s, n, fresh \cup more, ff))
  /\ UNCHANGED <<trunk, sess, wip, ent, sub, lock, orphan, misc>>

\* git failed part way: the answer is unknown, so defer.
DecideError(p, s, n) ==
  /\ ~calm /\ Choose(p, s, n)
  /\ Pick(p, "recD", s, n, <<>>)
  /\ UNCHANGED <<trunk, sess, wip, ent, sub, lock, orphan, misc>>

GatePass(p) ==
  /\ L(p).pc = "cand"
  /\ lander' = [lander EXCEPT ![p].pc = "gated",
                              ![p].add = [i \in DOMAIN @ |-> [@[i] EXCEPT !.gated = TRUE]]]
  /\ wip' = IF F("UnrefEarly") THEN [wip EXCEPT ![L(p).s][L(p).n] = 0] ELSE wip
  /\ UNCHANGED <<trunk, sess, ent, sub, lock, orphan, misc>>

GateFail(p) ==
  /\ L(p).pc = "cand" /\ Goto(p, "recB")
  /\ UNCHANGED <<trunk, sess, wip, ent, sub, lock, orphan, misc>>

\* The candidate goes into the entry before trunk can move. If that write
\* fails, trunk is not moved.
JournalOk(p) ==
  /\ L(p).pc = "gated"
  /\ ent' = IF F("NaiveReplay") THEN ent
            ELSE [ent EXCEPT ![L(p).s][L(p).n].j =
                    IF F("JournalLastOnly") THEN {L(p).old} ELSE @ \cup {L(p).old},
                  ![L(p).s][L(p).n].st = IF F("RecordBeforeAdvance") THEN "landed" ELSE @]
  /\ Goto(p, "journaled")
  /\ UNCHANGED <<trunk, sess, wip, sub, lock, orphan, misc>>

JournalFails(p) ==
  /\ ~calm /\ L(p).pc = "gated"
  /\ IF F("AdvanceUnjournaled") THEN Goto(p, "journaled") /\ UNCHANGED lock ELSE Release(p)
  /\ UNCHANGED <<trunk, sess, wip, ent, sub, orphan, misc>>

MergeStart(p) ==
  /\ L(p).pc = "journaled" /\ Goto(p, "merging")
  /\ UNCHANGED <<trunk, sess, wip, ent, sub, lock, orphan, misc>>

\* `git merge --ff-only` is the compare-and-swap on trunk.
MergeOk(p) ==
  /\ L(p).pc = "merging"
  /\ Len(trunk) = L(p).old \/ F("NoCAS")
  /\ trunk' = SubSeq(trunk, 1, L(p).old) \o L(p).add
  /\ Goto(p, "merged")
  /\ UNCHANGED <<sess, wip, ent, sub, lock, orphan, misc>>

\* Someone moved trunk. Try again from the start, or defer.
MergeMoved(p) ==
  /\ L(p).pc = "merging" /\ Len(trunk) /= L(p).old
  /\ \/ Release(p)
     \/ Goto(p, "recD") /\ UNCHANGED lock
  /\ UNCHANGED <<trunk, sess, wip, ent, sub, orphan, misc>>

\* A dirty main checkout, a person on another branch there, or a busy index.
MergeRefused(p) ==
  /\ L(p).pc = "merging" /\ Goto(p, "recD")
  /\ UNCHANGED <<trunk, sess, wip, ent, sub, lock, orphan, misc>>

MergeSeen(p) ==
  /\ L(p).pc = "merged"
  /\ Goto(p, IF F("EqualityCheck") /\ Len(trunk) /= L(p).old + Len(L(p).add) THEN "recD"
             ELSE IF F("UnrefFirst") THEN "unref" ELSE "recL")
  /\ UNCHANGED <<trunk, sess, wip, ent, sub, lock, orphan, misc>>

RecordLanded(p) ==
  /\ L(p).pc = "recL"
  /\ ent' = [ent EXCEPT ![L(p).s][L(p).n].st = "landed"]
  /\ IF F("UnrefFirst") THEN Release(p) ELSE Goto(p, "unref") /\ UNCHANGED lock
  /\ UNCHANGED <<trunk, sess, wip, sub, orphan, misc>>

Unref(p) ==
  /\ L(p).pc = "unref"
  /\ wip' = [wip EXCEPT ![L(p).s][L(p).n] = 0]
  /\ IF F("UnrefFirst") THEN Goto(p, "recL") /\ UNCHANGED lock ELSE Release(p)
  /\ UNCHANGED <<trunk, sess, ent, sub, orphan, misc>>

RecordBounced(p) ==
  /\ L(p).pc = "recB"
  /\ ent' = [ent EXCEPT ![L(p).s][L(p).n].st = "bounced"]
  /\ Release(p)
  /\ UNCHANGED <<trunk, sess, wip, sub, orphan, misc>>

\* Deferred: queued again. After the last try the lander asks once more whether
\* the work is on trunk: yes is landed, no is bounced. When it cannot tell, the
\* entry stays queued (RecordFails).
RecordDeferred(p) ==
  /\ L(p).pc = "recD"
  /\ LET st == IF E(p).tries + 1 < MaxTries THEN "queued"
               ELSE IF ~F("BlindBounce") /\ ProvenToBounce(L(p).s, E(p).k) THEN "landed"
               ELSE "bounced"
     IN /\ ent' = [ent EXCEPT ![L(p).s][L(p).n].tries = @ + 1, ![L(p).s][L(p).n].st = st]
        /\ IF st = "landed" THEN Goto(p, "unref") /\ UNCHANGED lock ELSE Release(p)
  /\ UNCHANGED <<trunk, sess, wip, sub, orphan, misc>>

\* The outcome is known but cannot be written. The entry stays as it was.
RecordFails(p) ==
  /\ ~calm /\ L(p).pc \in {"recL", "recB", "recD"}
  /\ IF F("UnrefUnsaved") /\ L(p).pc = "recL" THEN Goto(p, "unref") /\ UNCHANGED lock ELSE Release(p)
  /\ UNCHANGED <<trunk, sess, wip, ent, sub, orphan, misc>>

\* A lander can die between any two steps. Its git merge may live on; it then
\* keeps the lock, because it inherited it, until it exits.
Crash(p) ==
  /\ ~calm /\ L(p).pc /= "idle"
  /\ lander' = [lander EXCEPT ![p] = Idle]
  /\ \/ /\ L(p).pc = "merging" /\ orphan.pc = "idle"
        /\ orphan' = L(p)
        /\ lock' = IF F("OrphanMerge") THEN None ELSE "orphan"
     \/ /\ UNCHANGED orphan
        /\ lock' = IF lock = p THEN None ELSE lock
  /\ ent' = IF F("BounceOnCrash") /\ L(p).pc = "merged"
            THEN [ent EXCEPT ![L(p).s][L(p).n].st = "bounced"] ELSE ent
  /\ blocked' = (blocked \/ F("StaleDaemon"))
  /\ UNCHANGED <<trunk, sess, wip, sub, calm>>

OrphanEnds == orphan' = Idle /\ lock' = IF lock = "orphan" THEN None ELSE lock

OrphanMerges ==
  /\ orphan.pc = "merging" /\ Len(trunk) = orphan.old
  /\ trunk' = trunk \o orphan.add
  /\ OrphanEnds
  /\ UNCHANGED <<sess, wip, ent, sub, lander, misc>>

OrphanFails ==
  /\ orphan.pc = "merging"
  /\ OrphanEnds
  /\ UNCHANGED <<trunk, sess, wip, ent, sub, lander, misc>>

----------------------------------------------------------------------------
(* Removing a worktree: session end, the sweep, or a person. It may decide  *)
(* to at any time. The check asks whether the worktree is clean and its     *)
(* HEAD is proven landed. No commit can be made between the check and the   *)
(* delete: the remover holds the worktree's HEAD.lock and index.lock.       *)

RmAsk(s, ans) ==
  /\ wt[s] /\ rm[s] = "no" /\ ~dirty[s] /\ hd[s] > 0
  /\ ans = "yes" => \/ Proven(s, IF F("BranchOnly") THEN br[s] ELSE hd[s])
                    \/ F("RemoveUnchecked")
  /\ rm' = [rm EXCEPT ![s] = ans]
  /\ UNCHANGED <<trunk, hd, br, brEx, wt, dirty, wip, ent, sub, lander, lock, orphan, misc>>

RmKeep(s) == \* the answer was not yes, or the remover died
  /\ rm[s] /= "no"
  /\ rm' = [rm EXCEPT ![s] = "no"]
  /\ UNCHANGED <<trunk, hd, br, brEx, wt, dirty, wip, ent, sub, lander, lock, orphan, misc>>

RmDelete(s) ==
  /\ rm[s] = "yes" \/ (F("UnknownIsYes") /\ rm[s] = "unknown")
  /\ wt' = [wt EXCEPT ![s] = FALSE] /\ rm' = [rm EXCEPT ![s] = "no"]
  /\ dirty' = [dirty EXCEPT ![s] = FALSE]
  /\ UNCHANGED <<trunk, hd, br, brEx, wip, ent, sub, lander, lock, orphan, misc>>

\* A second check, then a compare-and-swap delete. Nobody writes the branch
\* once its worktree is gone.
RmBranch(s) ==
  /\ ~wt[s] /\ brEx[s] /\ Proven(s, br[s])
  /\ brEx' = [brEx EXCEPT ![s] = FALSE]
  /\ UNCHANGED <<trunk, hd, br, wt, dirty, rm, wip, ent, sub, lander, lock, orphan, misc>>

CalmDown ==
  /\ ~calm /\ calm' = TRUE
  /\ UNCHANGED <<trunk, sess, wip, ent, sub, lander, lock, orphan, blocked>>

----------------------------------------------------------------------------
Next ==
  \/ \E s \in Sessions : Edit(s)
  \/ \E s \in Sessions : CommitOnBranch(s)
  \/ \E s \in Sessions : CommitDetached(s)
  \/ PersonCommits
  \/ \E s \in Sessions : SubCreate(s)
  \/ \E s \in Sessions : SubRef(s)
  \/ \E s \in Sessions : SubSave(s)
  \/ \E s \in Sessions : SubShortcut(s)
  \/ \E s \in Sessions : SubUnref(s)
  \/ \E s \in Sessions : SubDone(s)
  \/ \E s \in Sessions : SubCrash(s)
  \/ \E p \in Procs : Take(p)
  \/ \E p \in Procs, s \in Sessions, n \in Entries : DecideGone(p, s, n)
  \/ \E p \in Procs, s \in Sessions, n \in Entries : DecideOnTrunk(p, s, n)
  \/ \E p \in Procs, s \in Sessions, n \in Entries : DecideOvertaken(p, s, n)
  \/ \E p \in Procs, s \in Sessions, n \in Entries : DecideConflict(p, s, n)
  \/ \E p \in Procs, s \in Sessions, n \in Entries : DecideCandidate(p, s, n)
  \/ \E p \in Procs, s \in Sessions, n \in Entries : DecideError(p, s, n)
  \/ \E p \in Procs : GatePass(p)
  \/ \E p \in Procs : GateFail(p)
  \/ \E p \in Procs : JournalOk(p)
  \/ \E p \in Procs : JournalFails(p)
  \/ \E p \in Procs : MergeStart(p)
  \/ \E p \in Procs : MergeOk(p)
  \/ \E p \in Procs : MergeMoved(p)
  \/ \E p \in Procs : MergeRefused(p)
  \/ \E p \in Procs : MergeSeen(p)
  \/ \E p \in Procs : RecordLanded(p)
  \/ \E p \in Procs : Unref(p)
  \/ \E p \in Procs : RecordBounced(p)
  \/ \E p \in Procs : RecordDeferred(p)
  \/ \E p \in Procs : RecordFails(p)
  \/ \E p \in Procs : Crash(p)
  \/ OrphanMerges
  \/ OrphanFails
  \/ \E s \in Sessions, a \in {"yes", "unknown"} : RmAsk(s, a)
  \/ \E s \in Sessions : RmKeep(s)
  \/ \E s \in Sessions : RmDelete(s)
  \/ \E s \in Sessions : RmBranch(s)

\* For safety `calm` stays FALSE: crashes and failed writes never stop.
Safe == Init /\ [][Next]_vars

LanderStep(p) ==
  \/ Take(p)
  \/ \E s \in Sessions, n \in Entries :
       \/ DecideGone(p, s, n) \/ DecideOnTrunk(p, s, n) \/ DecideConflict(p, s, n)
       \/ DecideOvertaken(p, s, n)
       \/ DecideCandidate(p, s, n) \/ DecideError(p, s, n)
  \/ GatePass(p) \/ GateFail(p) \/ JournalOk(p) \/ MergeStart(p)
  \/ MergeOk(p) \/ MergeMoved(p) \/ MergeRefused(p) \/ MergeSeen(p)
  \/ RecordLanded(p) \/ Unref(p) \/ RecordBounced(p) \/ RecordDeferred(p)

(* Assumed for liveness. Crashes and failed writes can happen any number of  *)
(* times and then stop (calm). Some process that can drain the queue keeps   *)
(* being started, a running lander keeps taking steps, and every git command *)
(* and gate command ends. Nothing is assumed about sessions, the person, the *)
(* main checkout or the remover.                                             *)
Fairness ==
  /\ WF_vars(CalmDown)
  /\ WF_vars(\E p \in Procs : LanderStep(p))
  /\ WF_vars(OrphanMerges \/ OrphanFails)

Live == Init /\ [][Next \/ CalmDown]_vars /\ Fairness
LiveUnfair == Init /\ [][Next \/ CalmDown]_vars
----------------------------------------------------------------------------
(* Rules *)

Elem == [s : Sessions \cup {Person}, k : 0..MaxCommits, n : 0..MaxEntries, ff : BOOLEAN, gated : BOOLEAN]
TypeOK ==
  /\ \A i \in DOMAIN trunk : trunk[i] \in Elem
  /\ hd \in [Sessions -> 0..MaxCommits] /\ br \in [Sessions -> 0..MaxCommits]
  /\ wip \in [Sessions -> [Entries -> 0..MaxCommits]]
  /\ \A s \in Sessions, n \in Entries :
       ent[s][n].st \in EntStates /\ ent[s][n].tries \in 0..MaxTries
  /\ \A p \in Procs : lander[p].pc \in Pcs
  /\ \A s \in Sessions : sub[s].pc \in SubPcs /\ rm[s] \in RmPcs
  /\ lock \in Procs \cup {None, "orphan"}

\* Rule 1: every commit is on trunk, on a ref, or in a worktree that exists.
R1_NoCommitLost ==
  \A s \in Sessions : \A k \in 1..hd[s] : OnTrunk(s, k) \/ Held(s, k)

\* Not one of the five rules: no uncommitted edit is deleted.
R1b_NoEditLost == [][\A s \in Sessions : wt[s] /\ ~wt'[s] => ~dirty[s]]_vars

\* Rule 2: trunk only grows, by one person's commit or by a gated candidate.
R2_TrunkForward ==
  [][trunk' = trunk \/
       /\ Len(trunk') > Len(trunk) /\ SubSeq(trunk', 1, Len(trunk)) = trunk
       /\ \A i \in (Len(trunk)+1)..Len(trunk') : trunk'[i].gated]_vars

\* Rule 3: at most one lander, counting one whose git merge outlived it.
R3_OneLander ==
  Cardinality({p \in Procs : lander[p].pc /= "idle"}) + (IF orphan.pc = "idle" THEN 0 ELSE 1) <= 1

\* Rule 4: an entry recorded as landed is on trunk, every commit of it.
R4_LandedIsTrue ==
  \A s \in Sessions, n \in Entries : ent[s][n].st = "landed" => AllOnTrunk(s, ent[s][n].k)

\* Rule 5: a wip ref goes only when its commits are on trunk.
R5_WipKept ==
  [][\A s \in Sessions, n \in Entries :
       wip[s][n] /= 0 /\ wip'[s][n] = 0 => AllOnTrunk(s, wip[s][n])]_vars

\* Stronger than rule 5: a queued entry keeps its ref until its outcome is stored.
R5b_QueuedHasRef ==
  \A s \in Sessions, n \in Entries : ent[s][n].st = "queued" => wip[s][n] /= 0

\* Rule 6: a bounce is never recorded for work that is on trunk.
R6_NoFalseBounce ==
  [][\A s \in Sessions, n \in Entries :
       ent[s][n].st /= "bounced" /\ ent'[s][n].st = "bounced" => ~AllOnTrunk(s, ent'[s][n].k)]_vars

\* Not one of the rules asked for: no commit is put on trunk twice. Landing it
\* twice undoes whatever was done to it in between.
R7_LandsOnce ==
  \A i, j \in DOMAIN trunk :
    (i < j /\ trunk[i].s /= Person) => <<trunk[i].s, trunk[i].k>> /= <<trunk[j].s, trunk[j].k>>

\* Liveness: every queued entry ends landed or bounced.
R8_EntriesEnd ==
  \A s \in Sessions, n \in Entries :
    (ent[s][n].st = "queued") ~> (ent[s][n].st \in {"landed", "bounced"})

----------------------------------------------------------------------------
(* Guard against an empty pass: the postcondition fails unless each of these *)
(* situations was visited. One TLC worker, the register is kept per worker.  *)

Situations ==
  {<<"entry", x>> : x \in EntStates} \cup {<<"lander", x>> : x \in Pcs}
  \cup {<<"submit", x>> : x \in SubPcs \ {"saved"}} \cup {<<"remove", x>> : x \in RmPcs}
  \cup {<<x, TRUE>> : x \in {"landed by fast-forward", "landed by replay", "person moved trunk",
         "on trunk but still queued", "worktree gone", "branch gone", "detached commit",
         "merge outlived its lander", "bounced, then landed by another entry",
         "entry file left empty by a crash", "two landers wanted the queue"}}

SituationsNow ==
  {<<"entry", ent[s][n].st>> : s \in Sessions, n \in Entries}
  \cup {<<"lander", lander[p].pc>> : p \in Procs}
  \cup {<<"submit", sub[s].pc>> : s \in Sessions} \cup {<<"remove", rm[s]>> : s \in Sessions}
  \cup {<<"landed by fast-forward", \E i \in DOMAIN trunk : trunk[i].ff>>,
        <<"landed by replay", \E i \in DOMAIN trunk : trunk[i].s /= Person /\ ~trunk[i].ff>>,
        <<"person moved trunk", \E i \in DOMAIN trunk : trunk[i].s = Person>>,
        <<"on trunk but still queued", lock = None /\
            \E s \in Sessions, n \in Entries : Queued(s, n) /\ JournalLanded(s, n)>>,
        <<"worktree gone", \E s \in Sessions : ~wt[s]>>,
        <<"branch gone", \E s \in Sessions : ~brEx[s]>>,
        <<"detached commit", \E s \in Sessions : hd[s] > br[s]>>,
        <<"merge outlived its lander", orphan.pc /= "idle">>,
        <<"bounced, then landed by another entry", \E s \in Sessions, n \in Entries :
            ent[s][n].st = "bounced" /\ AllOnTrunk(s, ent[s][n].k)>>,
        <<"entry file left empty by a crash", \E s \in Sessions, n \in Entries :
            ent[s][n].st = "empty" /\ sub[s].pc = "idle">>,
        <<"two landers wanted the queue", \E p, q \in Procs : p /= q /\ L(p).pc /= "idle"
            /\ \E s \in Sessions, n \in Entries : Queued(s, n)>>}

\* Used by some fault runs, so the trace found has one cause and no other.
NoCrash ==
  /\ \A p \in Procs : ~Crash(p) /\ ~RecordFails(p) /\ ~JournalFails(p)
  /\ \A p \in Procs, s \in Sessions, n \in Entries : ~DecideError(p, s, n)

\* For runs with LateProof: crashes let it land the same commits again without end.
ShortTrunk == Len(trunk) <= 4

ASSUME TLCSet(1, {})
Seen == LET new == SituationsNow \ TLCGet(1) IN new = {} \/ TLCSet(1, TLCGet(1) \cup new)
AllSeen == LET missing == Situations \ TLCGet(1)
           IN missing = {} \/ (PrintT(<<"NOT REACHED", missing>>) /\ FALSE)

Sym == Permutations(Procs) \cup Permutations(Sessions)
=============================================================================
