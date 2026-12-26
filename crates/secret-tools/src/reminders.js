// Reads and changes the reminders of this Mac. Gets a request as JSON through
// its input, and answers with JSON. eventkit.js comes before it.
const KIND = 1;
const PRIORITIES = { none: 0, high: 1, medium: 5, low: 9 };

function gregorian(zone) {
    const calendar = $.NSCalendar.calendarWithIdentifier('gregorian');
    if (zone) calendar.timeZone = $.NSTimeZone.timeZoneWithName(zone);
    return calendar;
}

/// A day, a time, or nothing.
function dueOf(reminder) {
    const parts = reminder.dueDateComponents;
    if (parts.isNil()) return undefined;
    // What is not set is a huge number.
    if (Number(parts.hour) > 24) {
        return `${Number(parts.year)}-${pad(Number(parts.month))}-${pad(Number(parts.day))}`;
    }
    return seconds(parts.calendar.isNil() ? gregorian().dateFromComponents(parts) : parts.date);
}

function dueParts(due, zone) {
    if (isDay(due)) {
        const parts = $.NSDateComponents.alloc.init;
        [parts.year, parts.month, parts.day] = due.split('-').map(Number);
        return parts;
    }
    const calendar = gregorian(zone);
    // Year, month, day, hour, minute, and second.
    const parts = calendar.componentsFromDate(4 | 8 | 16 | 32 | 64 | 128, date(due));
    parts.calendar = calendar;
    parts.timeZone = calendar.timeZone;
    return parts;
}

function priorityOf(reminder) {
    const priority = Number(reminder.priority);
    if (priority === 0) return undefined;
    return priority < 5 ? 'high' : priority === 5 ? 'medium' : 'low';
}

function describe(reminder) {
    const url = reminder.URL;
    const completed = reminder.completionDate;
    return {
        id: text(reminder.calendarItemIdentifier),
        title: text(reminder.title) || '',
        due: dueOf(reminder),
        list: reminder.calendar.isNil() ? undefined : text(reminder.calendar.title),
        completed: reminder.completed ? (completed.isNil() ? true : seconds(completed)) : undefined,
        priority: priorityOf(reminder),
        url: url.isNil() ? undefined : text(url.absoluteString),
        notes: shortened(reminder.notes),
        repeats: reminder.hasRecurrenceRules || undefined,
    };
}

function lists(store) {
    return list(store.calendarsForEntityType(KIND));
}

function listNamed(store, name) {
    const found = lists(store).filter((l) => text(l.calendarIdentifier) === name || text(l.title) === name);
    if (found.length === 0) throw new Error(`There is no list ${JSON.stringify(name)}.`);
    if (found.length > 1) throw new Error(`Several lists are named ${JSON.stringify(name)}. Give the id of one.`);
    return found[0];
}

/// macOS hands reminders over only later, unlike events.
function fetch(store, show, only) {
    const wanted = only ? $([only]) : $();
    const predicate = {
        open: () => store.predicateForIncompleteRemindersWithDueDateStartingEndingCalendars($(), $(), wanted),
        completed: () => store.predicateForCompletedRemindersWithCompletionDateStartingEndingCalendars($(), $(), wanted),
        all: () => store.predicateForRemindersInCalendars(wanted),
    }[show]();
    let found;
    store.fetchRemindersMatchingPredicateCompletion(predicate, (reminders) => { found = reminders; });
    const until = Date.now() + 40000;
    while (found === undefined) {
        if (Date.now() > until) throw new Error('macOS did not hand over the reminders in time.');
        $.NSRunLoop.currentRunLoop.runUntilDate($.NSDate.dateWithTimeIntervalSinceNow(0.02));
    }
    return list(found);
}

/// Open ones first, by when they are due, then completed ones, the latest first.
function order(a, b) {
    if (a.completed !== b.completed) return a.completed ? 1 : -1;
    return a.completed ? b.at - a.at : a.at - b.at;
}

function read(store, request) {
    const only = request.list ? listNamed(store, request.list) : null;
    let found = fetch(store, request.show, only);
    if (request.search) {
        const search = request.search.toLowerCase();
        const has = (value) => (text(value) || '').toLowerCase().includes(search);
        found = found.filter((r) => has(r.title) || has(r.notes));
    }
    let sorted = found.map((reminder) => {
        const [due, completed] = [dueOf(reminder), Boolean(reminder.completed)];
        const done = reminder.completionDate;
        const at = completed
            ? (done.isNil() ? 0 : seconds(done))
            : (due === undefined ? Number.MAX_VALUE : toSeconds(due));
        return { reminder, due, completed, at };
    });
    if (request.due_by) {
        const { day, before } = request.due_by;
        sorted = sorted.filter(({ due }) => due !== undefined && (isDay(due) ? due <= day : due < before));
    }
    sorted.sort(order);
    const usual = store.defaultCalendarForNewReminders;
    const usualId = usual.isNil() ? undefined : text(usual.calendarIdentifier);
    return {
        lists: lists(store).map((l) => ({
            id: text(l.calendarIdentifier),
            name: text(l.title),
            account: l.source.isNil() ? undefined : text(l.source.title),
            read_only: !l.allowsContentModifications || undefined,
            default: text(l.calendarIdentifier) === usualId || undefined,
        })),
        reminders: sorted.slice(0, LIMIT).map(({ reminder }) => describe(reminder)),
        more: Math.max(0, sorted.length - LIMIT),
    };
}

/// The very reminder that was approved. One that repeats keeps its id when it
/// moves on to the next date, so that is compared too.
function find(store, wanted) {
    const item = store.calendarItemWithIdentifier(wanted.id);
    if (!item.isNil() && item.isKindOfClass($.EKReminder)) {
        const due = dueOf(item);
        const sameDue = typeof due === 'number' && typeof wanted.due === 'number'
            ? Math.abs(due - wanted.due) < 60
            : due === wanted.due;
        if (sameDue && (text(item.title) || '') === wanted.title) return item;
    }
    throw new Error('There is no reminder with this id, title, and due. Read the reminders again.');
}

/// Also moves the alert that shows it when it is due.
function setDue(reminder, due, zone) {
    const alarms = list(reminder.alarms);
    const isForPlace = (alarm) => !alarm.structuredLocation.isNil();
    alarms.filter((a) => !isForPlace(a) && !a.absoluteDate.isNil()).forEach((a) => reminder.removeAlarm(a));
    if (due === '') {
        if (reminder.hasRecurrenceRules) throw new Error('A reminder that repeats needs a due date.');
        reminder.startDateComponents = $();
        reminder.dueDateComponents = $();
        return;
    }
    const parts = dueParts(due, zone);
    // It may not start after it is due.
    if (!reminder.startDateComponents.isNil()) reminder.startDateComponents = parts;
    reminder.dueDateComponents = parts;
    const hasOwn = alarms.some((a) => !isForPlace(a) && a.absoluteDate.isNil() && Number(a.relativeOffset) === 0);
    if (!isDay(due) && !hasOwn) reminder.addAlarm($.EKAlarm.alarmWithAbsoluteDate(date(due)));
}

function change(store, request) {
    const isNew = request.action === 'create';
    const reminder = isNew ? $.EKReminder.reminderWithEventStore(store) : find(store, request.reminder);
    const error = $();
    if (!isNew && !reminder.calendar.allowsContentModifications) throw new Error('This list is read-only.');
    if (request.action === 'delete') {
        const deleted = describe(reminder);
        check(store.removeReminderCommitError(reminder, true, error), error);
        return { reminder: deleted };
    }
    if (request.action === 'complete' || request.action === 'reopen') {
        const completed = request.action === 'complete';
        if (Boolean(reminder.completed) === completed) {
            throw new Error(`It is already ${completed ? 'completed' : 'open'}.`);
        }
        reminder.completed = completed;
    }
    if (request.list !== undefined) {
        reminder.calendar = listNamed(store, request.list);
    } else if (isNew) {
        const usual = store.defaultCalendarForNewReminders;
        if (usual.isNil()) throw new Error('There is no default list, so list is needed.');
        reminder.calendar = usual;
    }
    if (!reminder.calendar.allowsContentModifications) throw new Error('This list is read-only.');
    if (request.title !== undefined) reminder.title = request.title;
    if (request.notes !== undefined) reminder.notes = request.notes;
    if (request.priority !== undefined) reminder.priority = PRIORITIES[request.priority];
    if (request.due !== undefined) setDue(reminder, request.due, request.zone);
    if (request.repeat !== undefined) reminder.addRecurrenceRule(rule(request.repeat));
    check(store.saveReminderCommitError(reminder, true, error), error);
    return { reminder: describe(reminder) };
}
