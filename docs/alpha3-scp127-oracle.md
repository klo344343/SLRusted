# Alpha 3 SCP-127 acquisition investigation

The local 14.2.9 dedicated-server Oracle recorded both an admin grant and a real generated
locker pickup. The observer was an in-process server message sink, not a game client. It cannot
establish client delivery or audio playback.

For the recorded admin grant, owner registration preceded the first equip greeting. For the
locker pickup, the greeting was emitted during pickup, before the owner registration message.
The pickup was automatically selected. SLRusted now selects the item during locker collection
and queues the greeting before owner registration, with a regression test for both observers.
This corrects a confirmed ordering difference; it does not demonstrate the cause of the owner's
missing audio. The pickup's network lifetime and client handling still need comparison and
original-client acceptance.

The original recording's `locker_found` field is false despite a nonzero locker serial and
recorded locker pickup and equip messages. The probe checked Unity object nullness after destroying
the pickup. The probe now snapshots the result before destruction; the existing recording has not
been edited. Original game data and recordings are private and are not included in this repository.
