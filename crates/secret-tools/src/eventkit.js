// What calendar.js and reminders.js share. Each of them follows this and has
// KIND, read, and change. Times are seconds since 1970, and whole days are text
// like 2026-12-24.
ObjC.import('EventKit');

const LIMIT = 100;
const pad = (n) => String(n).padStart(2, '0');
const text = (value) => (value.isNil() ? undefined : ObjC.unwrap(value) || undefined);
const list = (value) => (value.isNil() ? [] : value.js);
const seconds = (date) => date.timeIntervalSince1970;
const date = (at) => $.NSDate.dateWithTimeIntervalSince1970(at);
const isDay = (moment) => typeof moment === 'string';

function toDay(at) {
    const d = new Date(at * 1000);
    return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
}

/// The start of a day, or of the one `later` days after it.
function fromDay(day, later = 0) {
    const [y, m, d] = day.split('-').map(Number);
    return new Date(y, m - 1, d + later).getTime() / 1000;
}

const toSeconds = (moment) => (isDay(moment) ? fromDay(moment) : moment);

function shortened(value) {
    const all = text(value);
    return all && all.length > 1000 ? `${all.slice(0, 1000)}… [cut here]` : all;
}

function rule(repeat) {
    const kind = ['day', 'week', 'month', 'year'].indexOf(repeat.every);
    const end = repeat.until === undefined
        ? $() : $.EKRecurrenceEnd.recurrenceEndWithEndDate(date(fromDay(repeat.until, 1) - 1));
    return $.EKRecurrenceRule.alloc.initRecurrenceWithFrequencyIntervalEnd(kind, repeat.interval || 1, end);
}

function check(ok, error) {
    if (ok) return;
    throw new Error(error.isNil() ? 'macOS refused, without a reason.' : `macOS says: ${text(error.localizedDescription)}`);
}

function answer(request) {
    const status = Number($.EKEventStore.authorizationStatusForEntityType(KIND));
    if (request.action === 'status' || status !== 3) return { status };
    const store = $.EKEventStore.alloc.init;
    try {
        return { status, ...(request.action === 'read' ? read(store, request) : change(store, request)) };
    } catch (error) {
        return { status, error: error.message };
    }
}

function run() {
    const input = $.NSFileHandle.fileHandleWithStandardInput.readDataToEndOfFile;
    const request = $.NSString.alloc.initWithDataEncoding(input, $.NSUTF8StringEncoding);
    return JSON.stringify(answer(JSON.parse(ObjC.unwrap(request))));
}
