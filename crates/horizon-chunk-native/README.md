# Native SaveDir backend

`install` registers the factory; nothing registers it yet. `NewWorlds::Anvil` opens only
dimensions that already have `chunks.horizon/`. `NewWorlds::Native` also creates that
directory when none of the three Anvil folders contains `.mca` files. A mixed dimension
is an error. The factory keys open stores by canonical dimension path. It waits for the
store to finish closing before releasing the entry. This is process-local; callers still
need the world's usual cross-process session lock.

One writer serializes batches per dimension. Pair reads, including installation of their
delta baseline, are serialized with writes to the same exact position. Unrelated chunk
loads can proceed during encode and sync. Encoding large batches uses a persistent pool.

A replacement base, deletion or NBT record is synced before removing its old delta. After
an interruption between commits, a native base ignores the old stamp; deletion and NBT
reads ignore the part key entirely. A later write to that position removes or overwrites
it. No cleanup runs after a newer delta starts writing. Only a durable write can seed the
tracker. A store write, sync or maintenance error clears the tracker and stops all further
backend operations until the last SaveDir closes and the store is reopened. An encode
failure writes nothing, forgets the batch's reservations and allows a later write.

Each successful batch runs a maintenance pass with a 1 MiB relocation budget, plus at
most one record beyond that budget. Relocations sync before the next write; a later pass
can truncate the released tail. Only touched regions are maintained. Region listings
consult one sector index and exclude delta, entity and POI keys.
