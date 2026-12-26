// Reads and changes the calendars of this Mac. Gets a request as JSON through
// its input, and answers with JSON. eventkit.js comes before it.
const KIND = 0;

/// An all-day event ends on its last day, just before midnight or at any
/// time before.
function times(event) {
    const [start, end] = [seconds(event.startDate), seconds(event.endDate)];
    if (!event.allDay) return [start, end];
    return [toDay(start), toDay(Math.max(start, end - 1))];
}

function describe(event) {
    const [starts, ends] = times(event);
    const url = event.URL;
    return {
        id: text(event.eventIdentifier),
        title: text(event.title) || '',
        starts,
        ends,
        calendar: text(event.calendar.title),
        location: text(event.location),
        url: url.isNil() ? undefined : text(url.absoluteString),
        notes: shortened(event.notes),
        repeats: event.hasRecurrenceRules || undefined,
        canceled: Number(event.status) === 3 || undefined,
        people: event.hasAttendees
            ? list(event.attendees).map((p) => text(p.name)).filter(Boolean).slice(0, 50)
            : undefined,
    };
}

function calendars(store) {
    return list(store.calendarsForEntityType(0));
}

function calendarNamed(store, name) {
    const found = calendars(store).filter((c) => text(c.calendarIdentifier) === name || text(c.title) === name);
    if (found.length === 0) throw new Error(`There is no calendar ${JSON.stringify(name)}.`);
    if (found.length > 1) throw new Error(`Several calendars are named ${JSON.stringify(name)}. Give the id of one.`);
    return found[0];
}

function between(store, from, to, only) {
    const wanted = only ? $([only]) : $();
    const predicate = store.predicateForEventsWithStartDateEndDateCalendars(date(from), date(to), wanted);
    return list(store.eventsMatchingPredicate(predicate));
}

function read(store, request) {
    const only = request.calendar ? calendarNamed(store, request.calendar) : null;
    let found = between(store, request.from, request.to, only);
    if (request.search) {
        const search = request.search.toLowerCase();
        const has = (value) => (text(value) || '').toLowerCase().includes(search);
        found = found.filter((e) => has(e.title) || has(e.location) || has(e.notes));
    }
    found.sort((a, b) => seconds(a.startDate) - seconds(b.startDate));
    const usual = store.defaultCalendarForNewEvents;
    const usualId = usual.isNil() ? undefined : text(usual.calendarIdentifier);
    return {
        calendars: calendars(store).map((c) => ({
            id: text(c.calendarIdentifier),
            name: text(c.title),
            account: c.source.isNil() ? undefined : text(c.source.title),
            read_only: !c.allowsContentModifications || undefined,
            default: text(c.calendarIdentifier) === usualId || undefined,
        })),
        events: found.slice(0, LIMIT).map(describe),
        more: Math.max(0, found.length - LIMIT),
    };
}

/// The very event that was approved. Those that repeat share an id, so the
/// start is needed to tell them apart.
function find(store, wanted) {
    const at = toSeconds(wanted.starts);
    const same = (event) => {
        const [starts] = times(event);
        const sameStart = isDay(starts) || isDay(wanted.starts)
            ? starts === wanted.starts
            : Math.abs(starts - wanted.starts) < 60;
        return text(event.eventIdentifier) === wanted.id && sameStart && (text(event.title) || '') === wanted.title;
    };
    const event = between(store, at - 1, at + 86400, null).find(same);
    if (!event) throw new Error('There is no event with this id, title, and start. Read the calendar again.');
    return event;
}

function move(event, starts, ends, zone, isNew) {
    const [oldStart, oldEnd] = isNew ? [] : times(event);
    const length = isNew ? 0 : seconds(event.endDate) - seconds(event.startDate);
    if (starts === undefined) starts = oldStart;
    if (ends === undefined) {
        if (isDay(starts)) {
            const days = isDay(oldStart)
                ? Math.round((fromDay(oldEnd) - fromDay(oldStart)) / 86400) : 0;
            ends = toDay(fromDay(starts, days));
        } else if (isNew || isDay(oldStart)) {
            throw new Error('ends is needed too.');
        } else {
            ends = starts + length;
        }
    }
    if (isDay(starts) !== isDay(ends)) throw new Error('starts and ends must both be days, or both have a time.');
    if (toSeconds(ends) < toSeconds(starts)) throw new Error('It would end before it starts.');
    if (!isDay(starts) && (isNew || isDay(oldStart))) event.timeZone = $.NSTimeZone.timeZoneWithName(zone);
    event.allDay = isDay(starts);
    event.startDate = date(toSeconds(starts));
    event.endDate = date(toSeconds(ends));
}

function change(store, request) {
    const isNew = request.action === 'create';
    const event = isNew ? $.EKEvent.eventWithEventStore(store) : find(store, request.event);
    const span = request.all_following ? 1 : 0;
    const error = $();
    if (!isNew && !event.calendar.allowsContentModifications) throw new Error('This calendar is read-only.');
    if (request.action === 'delete') {
        const deleted = describe(event);
        check(store.removeEventSpanCommitError(event, span, true, error), error);
        return { event: deleted };
    }
    if (request.calendar !== undefined) {
        event.calendar = calendarNamed(store, request.calendar);
    } else if (isNew) {
        const usual = store.defaultCalendarForNewEvents;
        if (usual.isNil()) throw new Error('There is no default calendar, so calendar is needed.');
        event.calendar = usual;
    }
    if (!event.calendar.allowsContentModifications) throw new Error('This calendar is read-only.');
    if (request.starts !== undefined || request.ends !== undefined) {
        move(event, request.starts, request.ends, request.zone, isNew);
    }
    if (request.title !== undefined) event.title = request.title;
    if (request.location !== undefined) event.location = request.location;
    if (request.notes !== undefined) event.notes = request.notes;
    if (request.url !== undefined) event.URL = request.url ? $.NSURL.URLWithString(request.url) : $();
    if (request.alerts !== undefined) {
        list(event.alarms).forEach((alarm) => event.removeAlarm(alarm));
        request.alerts.forEach((minutes) => event.addAlarm($.EKAlarm.alarmWithRelativeOffset(-60 * minutes)));
    }
    if (request.repeat !== undefined) event.addRecurrenceRule(rule(request.repeat));
    check(store.saveEventSpanCommitError(event, span, true, error), error);
    return { event: describe(event) };
}
