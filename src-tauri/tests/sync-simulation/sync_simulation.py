"""Simulates devices that share a vault through a cloud folder in which no list or key file is ever overwritten.

It checks the rules in docs/architecture-decisions/013-no-file-in-the-cloud-is-overwritten.md. Three
devices add, rename, delete and share files, and change contacts, settings and the password. Their syncs overlap and
can stop at any step. New files show up late, never arrive or arrive damaged. Devices are lost, copied or restored from
a backup. The provider brings old files back, or puts the whole folder back to an earlier day.

The checks run after every step and at the end. Each rule can also be broken on purpose: SITUATIONS has, for every
rule, the moment in which it matters, step by step. There the checks must pass with the rule and fail without it. The
tests of the real code need the same situations.

    python sync_simulation.py                  everything, in about a minute
    python sync_simulation.py "RULE"           the first random failures with that rule broken ("design" for none)

It needs Python 3.10 or newer, and nothing else. A random failure can be repeated with its seed.
"""

import copy
import os
import random
import sys
import time
from concurrent.futures import ProcessPoolExecutor

ROOT = ("node", 0)
NEVER = 10**9
LATEST = 7  # the most steps until a new file shows up in a listing
PATIENCE = 10  # must be longer than that
DEVICES = 3


class KeyFile:
    """Holds all vault keys so far, locked with one password. New lists use the key `current`.

    A key is (counter, device, number), so any two can be compared. Which keys a file holds can be seen without the
    password. The keys themselves can't.
    """

    def __init__(self, keys, current):
        self.keys = frozenset(keys)
        self.current = current

    def has_all_of(self, other):
        return self.keys >= other.keys and self.current >= other.current


class SavedList:
    """Everything that one device knew, encrypted with `key`."""

    def __init__(self, key, rows):
        self.key = key
        self.rows = rows


class Device:
    def __init__(self, identity):
        self.identity = identity
        self.counter = 0
        self.state = {}  # (row, field) -> (counter, device, value): all that a list contains
        self.outbox = set()  # blobs that wait for their upload
        self.keys = set()
        self.passwords = set()  # typed on this device, each named after the key that came with it
        self.key_file = None  # the newest that it knows, also if it isn't visible yet. It can always be sent again
        self.missing_since = None  # when it first looked and didn't find that key file
        self.waits_for_password = False
        self.listed_at = 0
        self.sent = {}  # what it uploaded, by name
        self.merged = set()  # names of lists


class Cloud:
    def __init__(self, simulation):
        self.simulation = simulation
        self.lists, self.key_files = {}, {}
        self.blobs, self.trash = set(), set()
        self.visible_from, self.uploaded_at, self.damaged = {}, {}, set()
        self.delay, self.damages = None, False  # what happens to the next uploads, if it isn't left to chance

    def upload(self, folder, name, content):
        chance = self.simulation.random
        now = self.simulation.now
        folder[name] = content
        self.uploaded_at[name] = now
        self.visible_from[name] = [now + chance.choice([0, 0, 0, 2, LATEST]) for _ in range(DEVICES)]
        if self.delay:
            self.visible_from[name] = [now + delay for delay in self.delay]
        if self.damages:
            self.damaged.add(name)
        if not self.simulation.calm:
            luck = chance.random()
            if luck < 0.03:
                self.visible_from[name] = [NEVER] * DEVICES
            elif luck < 0.06:
                self.damaged.add(name)

    def visible(self, folder, slot):
        return [name for name in folder if self.visible_from[name][slot] <= self.simulation.now]

    def intact(self, folder):
        """What a device could read once every delay has passed."""
        return {n: c for n, c in folder.items() if self.visible_from[n][0] < NEVER and n not in self.damaged}


# --- merging and showing ---------------------------------------------------------------------------------------------


def merge(state, rows, broken=None):
    """The same rule for every table: in each field the higher version wins, then the higher device, then the value."""
    keep_keys = broken == "the key of a deleted file stays on the list"
    for cell, new in rows.items():
        row, field = cell
        if field == "key" and (row, "gone") in state and not keep_keys:
            continue
        old = state.get(cell)
        higher = old is None or (new[:2] > old[:2] if broken == "no order between equal versions" else new > old)
        if higher:
            state[cell] = new
        if field == "gone" and not keep_keys:
            state.pop((row, "key"), None)


def shown(state, broken=None):
    """What the user sees. It follows from the merged rows alone, so it is the same everywhere, and it is never sent.

    Returns {file: (folder path, name)} and {folder path: the rows of that folder}.
    """
    rows, children = {}, {}
    for (row, field), version in state.items():
        if row[0] == "node":
            rows.setdefault(row, {})[field] = version
    for row, fields in rows.items():
        if "parent" in fields:
            children.setdefault(fields["parent"][2], []).append(row)
    if broken == "a newer change brings a deleted file back":
        for fields in rows.values():
            if "gone" in fields and max(version[:2] for version in fields.values()) != fields["gone"][:2]:
                del fields["gone"]
    files, folders = {}, {(): [ROOT]}

    def visit(members, path):
        found, groups, taken = [], {}, set()
        for row in (child for member in members for child in children.get(member, ())):
            if "blob" not in rows[row]:
                groups.setdefault(rows[row]["name"][2], []).append(row)  # folders with the same name are one folder
            elif "gone" not in rows[row]:
                found.append(row)
        for name, group in groups.items():
            if broken == "a deleted folder takes everything with it":
                group = [row for row in group if "gone" not in rows[row]]
            not_empty = visit(group, path + (name,))
            if not_empty or any("gone" not in rows[row] for row in group):
                taken.add(name)
                folders[path + (name,)] = sorted(group)
        if broken != "numbers equal names in the order of arrival":
            found.sort(key=lambda row: (rows[row]["name"][:2], row))
        stored = {rows[row]["name"][2] for row in found}
        for row in found:
            wanted = name = rows[row]["name"][2]
            number = 2
            while name in taken or (name != wanted and name in stored):
                name = f"{wanted} ({number})"
                number += 1
            taken.add(name)
            files[row] = (path, name)
        return bool(taken)

    visit([ROOT], ())
    return files, folders


def active_shares(state):
    """A share of a deleted file counts as revoked."""
    return {
        row
        for (row, field), version in state.items()
        if field == "file" and (row, "revoked") not in state and (version[2], "gone") not in state
    }


# --- the design ------------------------------------------------------------------------------------------------------


class Design:
    """The rules. At each `yield` another device can do something, or this one can stop."""

    def change_password(self, device):
        key = (max(device.keys)[0] + 1, device.identity, self.new_id())
        device.keys.add(key)
        device.passwords.add(key)
        self.send_key_file(device, key)

    def send_key_file(self, device, current):
        name, content = self.new_id(), KeyFile(device.keys, current)
        if self.broken != "forgets a new key file that isn't visible yet":
            device.key_file, device.missing_since = content, None
        device.sent[name] = content
        self.cloud.upload(self.cloud.key_files, name, content)

    def sync(self, slot):
        device = self.devices[slot]
        if not (yield from self.sync_key_files(slot)):
            return
        found = yield from self.merge_lists(slot)
        list_first = self.broken == "sends the list before the blobs"
        if not list_first:
            yield from self.send_blobs(device)
        yield from self.sync_lists(slot, found)
        if list_first:
            yield from self.send_blobs(device)

    def sync_key_files(self, slot):
        """If one key file has everything, removes the others. If none does, writes one. True if lists can be sent."""
        device, cloud = self.devices[slot], self.cloud
        device.listed_at = self.now
        seen = {name: cloud.key_files[name] for name in cloud.visible(cloud.key_files, slot)}
        yield
        trusts_names = self.broken == "removes key files after seeing only the name of the new one"
        for name in [name for name in seen if name in cloud.damaged and not (trusts_names and name in device.sent)]:
            del seen[name]
            if name in device.sent:
                cloud.key_files.pop(name, None)
                yield

        closed = []
        for name, found in seen.items():
            if found.current not in device.passwords and not self.was_replaced(device, found, seen):
                if self.user_types_password(slot, found):
                    device.passwords.add(found.current)
                else:
                    closed.append(name)
        device.waits_for_password = bool(closed)
        if closed and self.broken != "syncs without the new password":
            return False
        for name in closed:
            del seen[name]
        if not seen:  # the real app asks the user, because this can also be the wrong folder
            if self.broken == "puts a missing key file back at once" and device.key_file:
                device.missing_since = self.now
                self.check_key_file(slot, device.key_file.current)
                self.send_key_file(device, device.key_file.current)
            return False

        for found in seen.values():
            device.keys |= found.keys
        known = list(seen.values())
        if device.key_file and self.broken != "never puts a missing key file back":
            known.append(device.key_file)
        newest = max(found.current for found in known)
        usable = [name for name, found in seen.items() if found.current == newest]
        best = [name for name in usable if all(seen[name].has_all_of(other) for other in known)]
        if self.broken == "the newest key file always wins":
            best = usable
        if best:
            keep = min(best)
            device.key_file, device.missing_since = seen[keep], None
            for name in seen:
                if name != keep:
                    cloud.key_files.pop(name, None)
                    yield
            return True

        two_changes = usable and not (device.key_file and all(device.key_file.has_all_of(other) for other in known))
        if not two_changes:  # its own key file has everything, but isn't there: not yet, not any more, or it was lost
            if device.missing_since is None:
                device.missing_since = self.now
            if self.now - device.missing_since <= PATIENCE and self.broken != "puts a missing key file back at once":
                return bool(usable) or self.broken == "uses a key before its key file is visible"
        if self.nothing_changed(slot, seen):
            self.check_key_file(slot, newest)
            self.send_key_file(device, newest)
            yield
        return False  # the next sync uses it

    def was_replaced(self, device, found, seen):
        """Whether another key file has everything of this one. That can be seen without the password."""
        if self.broken == "asks for passwords that were replaced":
            return False
        others = list(seen.values()) + ([device.key_file] if device.key_file else [])
        return any(other.has_all_of(found) and other.current > found.current for other in others)

    def nothing_changed(self, slot, seen):
        """Looks again right before writing a key file. The first look can be old, if the computer was asleep since."""
        visible = self.cloud.visible(self.cloud.key_files, slot)
        same = {name for name in visible if name not in self.cloud.damaged} == set(seen)
        self.devices[slot].listed_at = self.now
        return same or self.broken == "doesn't look again before writing a key file"

    def merge_lists(self, slot):
        """Downloads and opens every visible list, and merges them in one transaction. Returns those that it opened."""
        device, cloud, found = self.devices[slot], self.cloud, {}
        for name in cloud.visible(cloud.lists, slot):
            yield
            if name not in cloud.lists:
                continue
            if self.broken == "removes lists after seeing only the name of the new one" and name in device.sent:
                found[name] = device.sent[name]
            elif name in cloud.damaged:
                if name in device.sent:
                    del cloud.lists[name]
            elif cloud.lists[name].key in device.keys:
                found[name] = cloud.lists[name]
            elif self.broken == "removes lists that it can't open":
                del cloud.lists[name]
        yield
        for name, saved in found.items():
            if name not in device.merged:
                merge(device.state, saved.rows, self.broken)
                device.merged.add(name)
                device.outbox -= {v[2] for (_, field), v in saved.rows.items() if field == "blob"}
        device.counter = max([device.counter] + [version[0] for version in device.state.values()])
        return found

    def send_blobs(self, device):
        for blob in sorted(device.outbox):
            if blob in device.outbox:
                self.cloud.blobs.add(blob)
                yield
                device.outbox.discard(blob)

    def rows_to_send(self, device):
        """Leaves out the files whose blob still waits, and all other files in that blob."""
        waiting = {row for (row, field), v in device.state.items() if field == "blob" and v[2] in device.outbox}
        if self.broken == "sends only a part of a packed blob":
            waiting = {row for row in waiting if (row, "gone") not in device.state}
        if self.broken == "sends the list before the blobs":
            waiting = set()
        return {cell: version for cell, version in device.state.items() if cell[0] not in waiting}

    def sync_lists(self, slot, found):
        """If one list has everything, removes the others. If none does, writes one."""
        device, cloud = self.devices[slot], self.cloud
        rows, current = self.rows_to_send(device), device.key_file.current
        complete = {name: saved.key for name, saved in found.items() if saved.rows == rows}
        newest = max([current] + [saved.key for saved in found.values()])
        best = [name for name, key in complete.items() if key == newest or self.broken == "keeps lists with an old key"]
        if not best:
            if rows and current not in complete.values():
                name = self.new_id()
                self.check_list(slot, current, rows)
                device.sent[name] = SavedList(current, dict(rows))
                cloud.upload(cloud.lists, name, device.sent[name])
                yield
            if self.broken == "removes lists before the new one is visible":
                for name in found:
                    cloud.lists.pop(name, None)
                    yield
            return
        keep = best[slot % len(best)] if self.broken == "equal lists have no order" else min(best)
        for name in found:
            if name != keep:
                cloud.lists.pop(name, None)
                yield

        packed = {}
        for (row, field), version in rows.items():
            if field == "blob":
                packed.setdefault(version[2], []).append((row, "gone") in rows)
        for blob, gone in packed.items():
            finished = any(gone) if self.broken == "removes a packed blob too early" else all(gone)
            if finished and blob in cloud.blobs:
                cloud.blobs.discard(blob)
                cloud.trash.add(blob)
                yield


# --- the users, bad luck and the checks ------------------------------------------------------------------------------


class Simulation(Design):
    def __init__(self, seed, broken=None):
        self.random, self.broken = random.Random(seed), broken
        self.now, self.last_id, self.calm = 0, 0, False
        self.cloud = Cloud(self)
        first, name = (0, 0, self.new_id()), self.new_id()
        self.cloud.key_files[name] = KeyFile([first], first)
        self.cloud.visible_from[name], self.cloud.uploaded_at[name] = [0] * DEVICES, 0
        self.devices = [Device(self.new_id()) for _ in range(DEVICES)]
        for device in self.devices:
            device.key_file = self.cloud.key_files[name]
            device.keys, device.passwords = {first}, {first}
        self.running = [None] * DEVICES
        self.wrong_clock = [self.random.randrange(60) for _ in range(DEVICES)]
        self.saved_cloud = self.saved_device = None
        # what the users did
        self.added, self.shared = {}, {}
        self.ended = set()  # deleted files and folders, and revoked shares
        self.changes = {}  # a value of a contact or setting -> (cell, the value that the user saw)
        # what is allowed to be gone, because only a lost device or lost cloud files had it
        self.excused_rows, self.excused_changes = set(), set()
        self.can_open_before, self.ended_before = set(), set()
        self.problems, self.waits, self.races = [], 0, 0

    def new_id(self):
        self.last_id += 1
        return self.last_id

    # --- the users ---

    def user_types_password(self, slot, found):
        """Sometimes only after a long time. Until then this device doesn't sync."""
        device = self.devices[slot]
        key_files = self.cloud.intact(self.cloud.key_files)
        seen = [content for name, content in key_files.items() if self.could_see(slot, name)]
        if any(other.has_all_of(found) and other.current > found.current for other in seen):
            self.problem("asks for a password that was replaced")
        typed = self.calm or device.key_file is None or self.random.random() < 0.05
        self.waits += not typed
        return typed

    def write(self, slot, row, field, value):
        device = self.devices[slot]
        device.counter += 1
        by_clock = self.broken == "takes versions from the clock"
        counter = self.now + self.wrong_clock[slot] if by_clock else device.counter
        device.state[(row, field)] = (counter, device.identity, value)
        if field == "gone" and self.broken != "the key of a deleted file stays on the list":
            device.state.pop((row, "key"), None)

    def edit(self, slot, row, field, value=True):
        """Changes a contact or a setting."""
        state = self.devices[slot].state
        before = state.get((row, field))
        change = (self.new_id(), value)
        self.changes[change] = ((row, field), before and before[2])
        self.write(slot, row, field, change)
        if self.broken == "one version for a whole row":
            for cell in [cell for cell in state if cell[0] == row and cell[1] != field]:
                self.write(slot, *cell, state[cell][2])

    def end(self, slot, rows, field):
        for row in rows:
            if (row, field) not in self.devices[slot].state:
                self.ended.add(row)
                self.write(slot, row, field, True)

    def share(self, slot, file):
        row = ("share", self.new_id())
        self.shared[row] = file
        self.write(slot, row, "file", file)
        return row

    def revoke(self, slot, row):
        self.end(slot, [row], "revoked")
        if self.broken == "takes a revoked share off the list":
            state = self.devices[slot].state
            del state[(row, "file")], state[(row, "revoked")]

    def act(self, slot):
        chance, state = self.random, self.devices[slot].state
        files, folders = shown(state, self.broken)
        action = chance.choices(
            ["add files", "add a folder", "delete a file", "delete a folder", "rename"]
            + ["contact", "setting", "share", "revoke"],
            [40, 10, 12, 6, 5, 12, 5, 6, 4],
        )[0]
        if action == "add files":
            self.add_files(slot, chance.choice(sorted(folders)), files, folders)
        elif action == "add a folder":
            path, name = chance.choice(sorted(folders)), chance.choice(["x", "y"])
            if path + (name,) not in folders and len(path) < 3:
                row = ("node", self.new_id())
                self.write(slot, row, "parent", folders[path][0])
                self.write(slot, row, "name", name)
        elif action == "delete a file" and files:
            self.end(slot, [chance.choice(sorted(files))], "gone")
        elif action == "delete a folder" and len(folders) > 1:
            children = {}
            for (row, field), version in state.items():
                if field == "parent":
                    children.setdefault(version[2], []).append(row)
            rows = list(folders[chance.choice(sorted(folders)[1:])])
            for row in rows:  # grows while it runs: everything in the folder that this device knows
                rows.extend(children.get(row, ()))
            self.end(slot, rows, "gone")
        elif action == "rename" and files:
            row, name = chance.choice(sorted(files)), chance.choice(["a.txt", "b.txt", "c.txt"])
            if (files[row][0], name) not in files.values():
                self.write(slot, row, "name", name)
        elif action == "contact":
            person = ("contact", chance.randrange(3))  # stands for the public key, so the same person is the same row
            present = state.get((person, "present"))
            if not present or not present[2][1]:
                self.edit(slot, person, "present", True)
            elif chance.random() < 0.15:
                self.edit(slot, person, "present", False)
            else:
                self.edit(slot, person, chance.choice(["name", "email"]))
        elif action == "setting":
            self.edit(slot, ("setting", chance.randrange(2)), "value")
        elif action == "share" and files:
            self.share(slot, chance.choice(sorted(files)))
        elif action == "revoke" and active_shares(state):
            self.revoke(slot, chance.choice(sorted(active_shares(state))))

    def add_files(self, slot, path, files, folders):
        """One or two files, in one blob."""
        device, blob = self.devices[slot], self.new_id()
        parent = next((row for row in folders[path] if (row, "gone") not in device.state), folders[path][0])
        for name in self.random.sample(["a.txt", "b.txt", "c.txt"], self.random.choice([1, 1, 2])):
            if (path, name) in files.values():
                continue
            row = ("node", self.new_id())
            self.added[row] = parent
            device.outbox.add(blob)
            for field, value in (("parent", parent), ("name", name), ("blob", blob), ("key", self.new_id())):
                self.write(slot, row, field, value)

    # --- bad luck ---

    def bad_luck(self, slot):
        cloud, other = self.cloud, self.random.randrange(DEVICES)
        kind = self.random.choice(
            ["device lost", "vault folder copied", "computer saved", "computer restored"]
            + ["cloud saved", "old files back", "cloud restored", "blob back"]
        )
        if kind == "device lost" and cloud.visible(cloud.key_files, slot):
            self.lose(lambda: self.replace_device(slot, Device(self.new_id()), fetch=True))
        elif kind == "vault folder copied" and other != slot:
            self.lose(lambda: self.replace_device(slot, copy.deepcopy(self.devices[other])))
        elif kind == "computer saved":
            self.saved_device = (slot, copy.deepcopy(self.devices[slot]))
        elif kind == "computer restored" and self.saved_device:
            self.lose(lambda: self.replace_device(self.saved_device[0], copy.deepcopy(self.saved_device[1])))
        elif kind == "cloud saved":
            self.saved_cloud = (dict(cloud.lists), dict(cloud.key_files))
        elif kind == "old files back" and self.saved_cloud:
            cloud.lists.update(self.saved_cloud[0])
            cloud.key_files.update(self.saved_cloud[1])
        elif kind == "cloud restored" and self.saved_cloud:
            self.lose(self.restore_cloud)
        elif kind == "blob back" and cloud.trash:
            cloud.blobs.add(self.random.choice(sorted(cloud.trash)))

    def replace_device(self, slot, device, fetch=False):
        self.devices[slot], self.running[slot] = device, None
        if fetch:
            for _ in self.sync_key_files(slot):
                pass
            for _ in self.merge_lists(slot):
                pass

    def restore_cloud(self):
        """Not during a sync: a device that is cleaning up can't notice it. The next sync repairs that, but no rule
        prevents it."""
        self.cloud.lists, self.cloud.key_files = dict(self.saved_cloud[0]), dict(self.saved_cloud[1])
        self.running = [None] * DEVICES

    def lose(self, event):
        """Excuses what only existed in the place that is lost, and nothing else."""
        rows, changes = self.held()
        event()
        rows_left, changes_left = self.held()
        self.excused_rows |= {row for row, _ in rows - rows_left}
        cells = {self.changes[change][0] for change in changes - changes_left}
        self.excused_changes |= {c for c, (cell, _) in self.changes.items() if cell in cells and c not in changes_left}
        state = self.cloud_state()
        self.can_open_before, self.ended_before = self.can_open(state), self.ended_in(state)

    def held(self):
        cloud, rows, changes = self.cloud, set(), set()
        key_files = cloud.intact(cloud.key_files).values()
        keys = set().union(*[device.keys for device in self.devices], *[found.keys for found in key_files])
        states = [device.state for device in self.devices]
        states += [saved.rows for saved in cloud.intact(cloud.lists).values() if saved.key in keys]
        blobs = cloud.blobs.union(*[device.outbox for device in self.devices])
        for state in states:
            for (row, field), version in state.items():
                if row[0] in ("contact", "setting"):
                    changes.add(version[2])
                elif field != "key" and (field != "blob" or version[2] in blobs):
                    rows.add((row, field))
        return rows, changes

    # --- the checks ---

    def problem(self, text):
        self.problems.append((self.now, text))

    def could_see(self, slot, name):
        """Whether the last look of this device at the key files showed this one."""
        listed_at = self.devices[slot].listed_at
        return self.cloud.visible_from[name][slot] <= listed_at and self.cloud.uploaded_at[name] < listed_at

    def check_key_file(self, slot, current):
        """A device is about to write a key file. Its password must not be one that was replaced."""
        cloud, device = self.cloud, self.devices[slot]
        for name, found in cloud.intact(cloud.key_files).items():
            if current in found.keys and found.current > current:
                was_there = device.missing_since is not None and cloud.uploaded_at[name] <= device.missing_since
                if was_there or self.could_see(slot, name):
                    self.problem("an old password is back")
                else:
                    self.races += 1  # sent in the last moments, so nobody can know. The next sync removes the old one

    def check_list(self, slot, key, rows):
        for name, found in self.cloud.intact(self.cloud.key_files).items():
            newer = key in found.keys and found.current > key
            if newer and self.could_see(slot, name):
                self.problem("a new list opens with an old password")
        if any(field == "key" and (row, "gone") in rows for row, field in rows):
            self.problem("a list has the key of a deleted file")

    def cloud_state(self):
        """What a new device gets if the user knows all passwords."""
        cloud, state = self.cloud, {}
        keys = set().union(*[found.keys for found in cloud.intact(cloud.key_files).values()])
        for saved in cloud.intact(cloud.lists).values():
            if saved.key in keys:
                merge(state, saved.rows, self.broken)
        return state

    def can_open(self, state):
        blobs = self.cloud.blobs
        return {
            row
            for row in self.added
            if (row, "gone") not in state and (row, "key") in state and state[(row, "blob")][2] in blobs
        }

    def ended_in(self, state):
        return {row for row, field in state if field in ("gone", "revoked")}

    def check_step(self):
        state = self.cloud_state()
        can_open, ended = self.can_open(state), self.ended_in(state)
        if self.can_open_before - can_open - self.ended - self.excused_rows:
            self.problem("a new device can no longer open a file")
        if self.ended_before - ended:
            self.problem("something deleted or revoked is back")
        listed = {row for row in self.added if (row, "blob") in state and (row, "gone") not in state}
        if listed - can_open - self.ended:
            self.problem("a list has a file without its blob")
        self.can_open_before, self.ended_before = can_open, ended

    def check_end(self):
        cloud, state = self.cloud, self.devices[0].state
        files, folders = shown(state, self.broken)
        for other in [device.state for device in self.devices[1:]] + [self.cloud_state()]:
            if other != state:
                self.problem("devices have different rows")
            if shown(other, self.broken) != (files, folders):
                self.problem("devices show something else")
        for row, parent in self.added.items():
            if row in self.excused_rows:
                continue
            if row in self.ended:
                if row in files:
                    self.problem("a deleted file is back")
            elif row not in files:
                self.problem("a file is lost")
            elif state[(row, "blob")][2] not in cloud.blobs or (row, "key") not in state:
                self.problem("a file can't be opened")
            elif parent != ROOT and parent not in self.excused_rows and parent not in folders[files[row][0]]:
                self.problem("a file is in another folder")
        if len(set(files.values())) != len(files) or any(path + (name,) in folders for path, name in files.values()):
            self.problem("two files with the same name")
        for row, file in self.shared.items():
            if row in self.excused_rows or file in self.excused_rows:
                continue
            if (row in active_shares(state)) != (row not in self.ended and file not in self.ended):
                self.problem("a revoked share is back" if row in self.ended else "a share is lost")
        for change, (cell, before) in self.changes.items():
            if change in self.excused_changes:
                continue
            final = state[cell][2] if cell in state else None
            if final is None:
                self.problem("a contact or setting is lost")
            while before:
                if before == final:
                    self.problem("an old value won over a newer one")
                    break
                before = self.changes[before][1]
        key_files, lists = list(cloud.intact(cloud.key_files).values()), cloud.intact(cloud.lists).values()
        if len(key_files) != 1:
            self.problem(f"{len(key_files)} passwords open the vault")
        elif key_files[0].current != max(key for device in self.devices for key in device.keys):
            self.problem("an old password is back")
        elif any(saved.key != key_files[0].current for saved in lists if saved.key in key_files[0].keys):
            self.problem("a list still opens with an old password")

    # --- the run ---

    def continue_sync(self, slot):
        """Starts a sync, or does the next step of the one that runs."""
        if self.running[slot] is None:
            self.running[slot] = self.sync(slot)
        if next(self.running[slot], "done") == "done":
            self.running[slot] = None

    def run(self, steps=500):
        for self.now in range(steps):
            slot, luck = self.random.randrange(DEVICES), self.random.random()
            device = self.devices[slot]
            if luck < 0.16:
                self.act(slot)  # also while this device syncs
            elif luck < 0.17:
                if self.running[slot] is None and device.key_file and not device.waits_for_password:
                    self.change_password(device)
            elif luck < 0.185:
                self.bad_luck(slot)
            elif luck < 0.20:
                self.running[slot] = None  # the app stops
            else:
                self.continue_sync(slot)
            self.check_step()
        self.calm = True  # every password is typed, and all uploads arrive
        for self.now in range(steps, steps + 1500):
            for slot in range(DEVICES):
                self.continue_sync(slot)
            if self.now > steps + 60 and self.now % 20 == 0 and self.finished():
                break
        self.check_end()
        return self.problems

    def finished(self):
        cloud, state = self.cloud, self.devices[0].state
        key_files, lists = list(cloud.intact(cloud.key_files).values()), cloud.intact(cloud.lists).values()
        return (
            len(key_files) == 1
            and all(device.state == state and not device.outbox for device in self.devices)
            and all(saved.key == key_files[0].current and saved.rows == state for saved in lists)
        )


# --- each rule, step by step -----------------------------------------------------------------------------------------


class Situation(Simulation):
    """No chance: a new file is intact and visible at once, unless `cloud` is told otherwise."""

    def __init__(self, broken):
        super().__init__(0, broken)
        self.calm, self.cloud.delay = True, [0] * DEVICES
        self.password_unknown = set()  # devices whose user doesn't type a new password yet

    def user_types_password(self, slot, found):
        return super().user_types_password(slot, found) and slot not in self.password_unknown

    def step(self, work):
        """One step of a sync. True until it is done."""
        self.now += 1
        running = next(work, "done") != "done"
        self.check_step()
        return running

    def sync_all_of(self, *slots):
        for slot in slots:
            self.go_on(self.sync(slot))

    def go_on(self, work, until=lambda: False):
        while not until() and self.step(work):
            pass

    def add(self, slot, count=1, parent=ROOT, name=None):
        """Adds files that share one blob, and returns their rows."""
        blob, rows = self.new_id(), []
        for _ in range(count):
            row = ("node", self.new_id())
            self.added[row] = parent
            self.devices[slot].outbox.add(blob)
            fields = {"parent": parent, "name": name or f"{row[1]}.txt", "blob": blob, "key": self.new_id()}
            for field, value in fields.items():
                self.write(slot, row, field, value)
            rows.append(row)
        return rows

    def add_folder(self, slot):
        row = ("node", self.new_id())
        self.write(slot, row, "parent", ROOT)
        self.write(slot, row, "name", "x")
        return row

    def finish(self):
        self.cloud.delay, self.cloud.damages, self.password_unknown = [0] * DEVICES, False, set()
        for _ in range(6):
            self.sync_all_of(0, 1, 2)
        self.check_end()


# keys


def new_password_not_typed_yet(s):
    s.password_unknown = {1}
    s.change_password(s.devices[0])
    s.add(1)
    s.sync_all_of(1)


def two_passwords_one_after_the_other(s):
    s.change_password(s.devices[0])
    s.change_password(s.devices[0])
    s.sync_all_of(1)  # must only ask for the second


def two_passwords_at_the_same_moment(s):
    s.change_password(s.devices[0])
    s.add(0)
    s.sync_all_of(0, 0)  # its list needs the key that only its own key file has
    s.change_password(s.devices[1])  # hasn't seen the other one yet
    s.sync_all_of(2)


def new_key_file_never_arrives(s):
    s.cloud.delay = [NEVER] * DEVICES
    s.change_password(s.devices[0])


def new_key_file_never_arrives_but_the_list_does(s):
    s.add(0)
    s.sync_all_of(0, 0)
    s.cloud.delay = [NEVER] * DEVICES
    s.change_password(s.devices[0])
    s.cloud.delay = [0] * DEVICES
    s.sync_all_of(0, 0)


def new_key_file_arrives_damaged(s):
    s.add(0)
    s.sync_all_of(0, 0)
    s.cloud.damages = True
    s.change_password(s.devices[0])
    s.sync_all_of(0)


def new_key_file_shows_up_late(s):
    s.cloud.delay = [0, LATEST, 0]
    s.change_password(s.devices[0])
    s.sync_all_of(0)  # removes the old key file
    s.sync_all_of(1)  # finds no key file at all


def provider_puts_the_old_key_file_back(s):
    old = dict(s.cloud.key_files)
    s.change_password(s.devices[0])
    s.sync_all_of(0, 1, 2)
    s.cloud.key_files = old


def computer_sleeps_before_it_writes_a_key_file(s):
    provider_puts_the_old_key_file_back(s)
    s.sync_all_of(0, 1)
    s.now += PATIENCE + 1
    asleep = s.sync(1)
    s.step(asleep)  # has looked, and falls asleep
    s.sync_all_of(0, 0)
    s.change_password(s.devices[0])
    s.sync_all_of(0, 0)
    s.go_on(asleep)


# lists and blobs


def new_list_never_arrives(s):
    s.add(0)
    s.sync_all_of(0, 0)
    s.add(0)
    s.cloud.delay = [NEVER] * DEVICES
    s.sync_all_of(0)


def new_list_arrives_damaged(s):
    s.add(0)
    s.sync_all_of(0, 0)
    s.add(0)
    s.cloud.damages = True
    s.sync_all_of(0, 0)


def list_is_visible_before_its_key_file(s):
    s.cloud.delay = [0, LATEST, 0]
    work = s.sync(1)
    s.step(work)  # has looked at the key files
    s.change_password(s.devices[0])
    s.cloud.delay = [0] * DEVICES
    s.add(0)
    s.sync_all_of(0)
    s.go_on(work)


def password_changed_after_the_last_list(s):
    s.add(0)
    s.sync_all_of(0, 1, 2)
    s.change_password(s.devices[0])


def two_devices_clean_up_equal_lists(s):
    s.add(0)
    s.sync_all_of(0, 0, 1, 1)
    [saved] = s.cloud.lists.values()
    s.cloud.upload(s.cloud.lists, s.new_id(), SavedList(saved.key, dict(saved.rows)))
    first, second = s.sync(0), s.sync(1)
    while any([s.step(first), s.step(second)]):
        pass


def a_new_file(s):
    s.add(0)


def file_deleted_before_its_blob_is_sent(s):
    s.add(0)
    work = s.sync(0)
    s.go_on(work, until=lambda: s.cloud.blobs)
    deleted, _ = s.add(0, count=2)  # while the first blob is being sent
    s.end(0, [deleted], "gone")
    s.go_on(work)
    s.sync_all_of(1)
    work = s.sync(0)
    s.go_on(work, until=lambda: len(s.cloud.blobs) == 2)
    s.sync_all_of(1)  # must not take the blob for one that nobody needs
    s.go_on(work)


def one_of_two_packed_files_deleted(s):
    deleted, _ = s.add(0, count=2)
    s.sync_all_of(0, 0)
    s.end(0, [deleted], "gone")


# merging


def file_deleted(s):
    [row] = s.add(0)
    s.sync_all_of(0)
    s.end(0, [row], "gone")


def file_deleted_and_renamed(s):
    [row] = s.add(0)
    s.sync_all_of(0, 1)
    s.end(0, [row], "gone")
    s.write(1, row, "name", "b.txt")
    s.write(1, row, "name", "c.txt")


def file_added_to_a_deleted_folder(s):
    folder = s.add_folder(0)
    s.sync_all_of(0, 1)
    s.end(0, [folder], "gone")
    s.add(1, parent=folder)


def two_files_with_the_same_name(s):
    s.add(0, name="a.txt")
    s.add(1, name="a.txt")


def clock_is_wrong(s):
    s.wrong_clock = [50, 0, 0]
    s.edit(0, ("setting", 0), "value")
    s.sync_all_of(0, 1)
    s.edit(1, ("setting", 0), "value")


def two_fields_of_one_contact_changed(s):
    s.edit(0, ("contact", 0), "present")
    s.edit(0, ("contact", 0), "name")
    s.edit(0, ("contact", 0), "email")
    s.sync_all_of(0, 1)
    s.edit(0, ("contact", 0), "name")
    s.edit(1, ("contact", 0), "email")


def vault_folder_copied(s):
    s.replace_device(1, copy.deepcopy(s.devices[0]))
    for slot in (0, 1):
        s.edit(slot, ("setting", 0), "value")


def share_revoked(s):
    [file] = s.add(0)
    share = s.share(0, file)
    s.sync_all_of(0, 1)
    s.revoke(0, share)


SITUATIONS = {
    # keys
    "syncs without the new password": new_password_not_typed_yet,
    "asks for passwords that were replaced": two_passwords_one_after_the_other,
    "the newest key file always wins": two_passwords_at_the_same_moment,
    "forgets a new key file that isn't visible yet": new_key_file_never_arrives,
    "uses a key before its key file is visible": new_key_file_never_arrives_but_the_list_does,
    "removes key files after seeing only the name of the new one": new_key_file_arrives_damaged,
    "puts a missing key file back at once": new_key_file_shows_up_late,
    "never puts a missing key file back": provider_puts_the_old_key_file_back,
    "doesn't look again before writing a key file": computer_sleeps_before_it_writes_a_key_file,
    # lists and blobs
    "removes lists before the new one is visible": new_list_never_arrives,
    "removes lists after seeing only the name of the new one": new_list_arrives_damaged,
    "removes lists that it can't open": list_is_visible_before_its_key_file,
    "keeps lists with an old key": password_changed_after_the_last_list,
    "equal lists have no order": two_devices_clean_up_equal_lists,
    "sends the list before the blobs": a_new_file,
    "sends only a part of a packed blob": file_deleted_before_its_blob_is_sent,
    "removes a packed blob too early": one_of_two_packed_files_deleted,
    # merging
    "the key of a deleted file stays on the list": file_deleted,
    "a newer change brings a deleted file back": file_deleted_and_renamed,
    "a deleted folder takes everything with it": file_added_to_a_deleted_folder,
    "numbers equal names in the order of arrival": two_files_with_the_same_name,
    "takes versions from the clock": clock_is_wrong,
    "one version for a whole row": two_fields_of_one_contact_changed,
    "no order between equal versions": vault_folder_copied,
    "takes a revoked share off the list": share_revoked,
}


def problems_in(situation, broken):
    simulation = Situation(broken)
    situation(simulation)
    simulation.finish()
    return sorted({text for _, text in simulation.problems})


def run_many(job):
    first_seed, broken, seconds = job
    start, runs, failed, texts, waits, races = time.time(), 0, 0, {}, 0, 0
    while time.time() - start < seconds:
        simulation = Simulation(first_seed + runs, broken)
        problems = simulation.run()
        runs += 1
        failed += bool(problems)
        waits += simulation.waits
        races += simulation.races
        for text in {text for _, text in problems}:
            texts[text] = texts.get(text, 0) + 1
    return runs, failed, texts, waits, races


def main():
    if len(sys.argv) > 1:
        return show_failures(None if sys.argv[1] == "design" else sys.argv[1])
    as_expected = True
    for rule, situation in SITUATIONS.items():
        kept, broken = problems_in(situation, None), problems_in(situation, rule)
        as_expected &= not kept and bool(broken)
        print(f"{situation.__name__}: {kept or 'ok'}. Broken: {rule}: {broken or 'NOT NOTICED'}")
    workers = max(1, min(8, (os.cpu_count() or 2) // 2))
    with ProcessPoolExecutor(workers) as pool:
        for rule in [None, *SITUATIONS]:
            jobs = [(part * 10**7, rule, 1 if rule else 25) for part in range(workers)]
            results = list(pool.map(run_many, jobs))
            runs, failed, waits, races = (sum(result[index] for result in results) for index in (0, 1, 3, 4))
            print(f"random runs, {'broken: ' + rule if rule else 'the design'}: {failed} of {runs} failed", flush=True)
            if not rule:
                as_expected &= not failed
                print(f"  {waits} times a sync waited for a password")
                print(f"  {races} times an old key file was written in the same moment as a newer one")
    print("as expected" if as_expected else "NOT AS EXPECTED")
    sys.exit(not as_expected)


def show_failures(rule):
    if rule and rule not in SITUATIONS:
        sys.exit("Unknown rule. Choose one of:\n  " + "\n  ".join(SITUATIONS))
    start, seed, failures = time.time(), 0, 0
    while time.time() - start < 40 and failures < 5:
        problems = Simulation(seed, rule).run()
        if problems:
            failures += 1
            print(f"seed {seed}:", "; ".join(f"step {step}: {text}" for step, text in problems[:3]))
        seed += 1
    print(f"{seed} runs")


if __name__ == "__main__":
    main()
