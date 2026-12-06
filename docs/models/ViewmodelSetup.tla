---------------------------- MODULE ViewmodelSetup ----------------------------
(* `nades-pack setup viewmodel`: fetch the game's index, the archives its     *)
(* file names point at, then export; the export names archives nobody could   *)
(* know of beforehand (textures), which are fetched before it is tried again; *)
(* then the pack is written whole. A run may be killed at any step and run    *)
(* again. An archive killed mid-download stays on disk at full size with      *)
(* holes in it ("partial"). crates/packer/src/setup.rs is the implementation: *)
(* Journal is Fetcher::fetch's .nades-fetching file, Repair archives_damaged. *)
(* Check it with TLC: Journal and Repair each TRUE or FALSE, Known = {"k1",   *)
(* "k2"}, Hidden = {"h1"}, MaxKills = 2; invariants PackFromWholeArchives and *)
(* NeverStuck, properties RerunTouchesNothing and EventuallyBuilt. With       *)
(* neither, NeverStuck and EventuallyBuilt fail: kill a download, run again.  *)
EXTENDS Naturals, FiniteSets

CONSTANTS Known,       \* archives the index points at
          Hidden,      \* archives only an export names
          MaxKills,    \* how often a run may be killed
          Journal,     \* TRUE: archives being fetched are written down first
          Repair       \* TRUE: an export that fails naming no archive has them all checked

Archives == Known \cup Hidden

VARIABLES phase,       \* where this run is
          index,       \* the game's index on disk
          disk,        \* each archive on disk
          fetching,    \* on disk: archives a fetch began and has not finished
          getting,     \* this run: archives handed to the downloader
          named,       \* this run: hidden archives the export named
          pack,        \* the view-model pack on disk
          kills

vars == <<phase, index, disk, fetching, getting, named, pack, kills>>

Init == /\ phase = "idle" /\ index = "missing" /\ pack = "none" /\ kills = 0
        /\ disk = [a \in Archives |-> "missing"]
        /\ fetching = {} /\ getting = {} /\ named = {}

\* What a fetch hands to the downloader, which checks and completes whatever
\* it is handed. Without the journal only what is not on disk is handed over.
ToGet(wanted) == {a \in wanted : disk[a] = "missing"} \cup (IF Journal THEN fetching ELSE {})

Start == /\ phase = "idle"
         /\ phase' = IF pack = "built" THEN "done" ELSE "index"
         /\ named' = {} /\ getting' = {}
         /\ UNCHANGED <<index, disk, fetching, pack, kills>>

FetchIndex == /\ phase = "index"
              /\ index' = "present"
              /\ getting' = ToGet(Known)
              /\ fetching' = IF Journal THEN fetching \cup ToGet(Known) ELSE fetching
              /\ phase' = "fetch"
              /\ UNCHANGED <<disk, named, pack, kills>>

Download(a) == /\ phase = "fetch" /\ a \in getting /\ disk[a] # "complete"
               /\ disk' = [disk EXCEPT ![a] = IF @ = "missing" THEN "partial" ELSE "complete"]
               /\ UNCHANGED <<phase, index, fetching, getting, named, pack, kills>>

FetchDone == /\ phase = "fetch"
             /\ \A a \in getting : disk[a] = "complete"
             /\ fetching' = fetching \ getting
             /\ phase' = "export"
             /\ UNCHANGED <<index, disk, getting, named, pack, kills>>

\* The export reads every archive. A missing one is named, and fetched. One with
\* holes fails it with an error that names nothing to fetch: with Repair the
\* archives are then checked against the index and the bad ones fetched again;
\* without it the run stops there.
Export == /\ phase = "export"
          /\ LET broken  == {a \in Archives : disk[a] = "partial"}
                 missing == {a \in Archives : disk[a] = "missing"}
                 again   == IF Repair THEN broken ELSE {}
                 get     == ToGet(missing) \cup again
             IN  IF broken # {} /\ ~Repair THEN
                      /\ phase' = "stuck"
                      /\ UNCHANGED <<getting, named, fetching>>
                 ELSE IF broken \cup missing # {} THEN
                      /\ named' = named \cup missing
                      /\ getting' = get
                      /\ fetching' = IF Journal THEN fetching \cup get ELSE fetching
                      /\ phase' = "fetch"
                 ELSE /\ phase' = "write"
                      /\ UNCHANGED <<getting, named, fetching>>
          /\ UNCHANGED <<index, disk, pack, kills>>

\* Written beside itself and renamed: whole or not at all.
Write == /\ phase = "write"
         /\ pack' = "built" /\ phase' = "done"
         /\ UNCHANGED <<index, disk, fetching, getting, named, kills>>

\* Someone runs it again after it failed.
Again == /\ phase = "stuck" /\ phase' = "idle"
         /\ UNCHANGED <<index, disk, fetching, getting, named, pack, kills>>

Kill == /\ phase \in {"index", "fetch", "export", "write"} /\ kills < MaxKills
        /\ phase' = "idle" /\ kills' = kills + 1
        /\ getting' = {} /\ named' = {}
        /\ UNCHANGED <<index, disk, fetching, pack>>

\* Run once more after it is done: nothing to do.
Rerun == /\ phase = "done" /\ phase' = "idle"
         /\ UNCHANGED <<index, disk, fetching, getting, named, pack, kills>>

Progress == Start \/ FetchIndex \/ (\E a \in Archives : Download(a)) \/ FetchDone \/ Export \/ Write \/ Again
Next == Progress \/ Kill \/ Rerun

Spec == Init /\ [][Next]_vars /\ WF_vars(Progress)

\* The pack is only ever made from whole archives.
PackFromWholeArchives == pack = "built" => \A a \in Archives : disk[a] = "complete"
\* The export never meets an archive with holes.
NeverStuck == phase # "stuck"
\* Once the pack is built, running again changes nothing on disk.
RerunTouchesNothing == [][pack = "built" => (disk' = disk /\ pack' = pack /\ index' = index)]_vars
\* However often it is killed, running it again gets the pack built.
EventuallyBuilt == <>(pack = "built")
===============================================================================
