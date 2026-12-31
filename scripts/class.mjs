// Twenty seconds of a class in a terminal, with this script as the teacher and as a learner. When the server is killed on
// the way, both wait until it is back and go on where they were, as the apps do.
//   node scripts/class.mjs [http://localhost:4029]
const server = process.argv[2] ?? 'http://localhost:4029';
const LONG = 20_000;
const cookies = {};

async function ask(method, path, body) {
  const site = path.split('/')[0];
  const headers = { 'content-type': 'application/json', cookie: cookies[site] ?? '' };
  const answer = await fetch(`${server}/api/${path}`, { method, headers, body: body && JSON.stringify(body) });
  if (!answer.ok) throw new Error(`${path}: ${answer.status} ${await answer.text()}`);
  for (const cookie of answer.headers.getSetCookie()) cookies[site] = cookie.split(';')[0];
  return answer;
}
const json = async (...what) => (await ask(...what)).json();
const file = async (path) => Buffer.from(await (await ask('GET', path)).arrayBuffer());

/** Where every record of a lane ends, and when it happens. */
function records(lane) {
  const all = [];
  let [place, at] = [0, 0];
  /** Seven bits at a time, the low ones first. */
  const number = () => {
    for (let value = 0, by = 1; ; by *= 128) {
      const byte = lane[place++];
      value += (byte & 127) * by;
      if (byte < 128) return value;
    }
  };
  while (place < lane.length) {
    const long = number();
    const end = place + long;
    place += 1; // its kind
    at += number();
    all.push({ at, end });
    place = end;
  }
  return all;
}

/** One window with the class in it. */
class Window {
  lanes = [0, 1, 2, 3].map(() => Buffer.alloc(0));
  /** So much of each lane the server has for certain. */
  sure = [0, 0, 0, 0];
  over = new Promise((done) => (this.leave = done));

  constructor(name, site, id) {
    Object.assign(this, { name, site, id });
    this.call();
  }
  call() {
    const headers = { cookie: cookies[this.site] };
    const line = new WebSocket(`${server.replace('http', 'ws')}/api/${this.site}/classes/${this.id}/live`, { headers });
    line.binaryType = 'arraybuffer';
    line.onopen = () => line.send(JSON.stringify({ from: this.sure, app: 'terminal' }));
    line.onmessage = ({ data }) => (typeof data === 'string' ? this.hear(JSON.parse(data)) : this.read(Buffer.from(data)));
    line.onclose = line.onerror = ({ code }) => {
      if (code === 4000) return this.leave();
      if (this.line !== line) return;
      if (this.open) say(`${this.name} has lost the line`);
      [this.open, this.line] = [false, null];
      setTimeout(() => this.call(), 300);
    };
    this.line = line;
  }
  now() {
    return this.clock + performance.now();
  }
  hear(said) {
    if (said.k === 'hello') {
      this.clock = said.now - performance.now();
      this.open = true;
      if (this.view) say(`${this.name} is back`);
      // What was written in the meantime, and what nobody has answered yet.
      this.lanes.forEach((lane, n) => lane.length > this.sure[n] && this.send(n, this.sure[n]));
    }
    if (said.k === 'room') this.view = said.view;
    if (said.k === 'ack') this.sure[said.lane] = Math.max(this.sure[said.lane], said.long);
  }
  read(message) {
    const [n, place, piece] = [message[0], message.readUInt32BE(1), message.subarray(5)];
    // A teacher hears the last words again when the answer to them was lost with the line.
    const known = this.lanes[n].subarray(place, place + piece.length);
    if (place > this.lanes[n].length || !known.equals(piece.subarray(0, known.length))) fail(`${this.name} hears another class`);
    this.add(n, piece.subarray(known.length));
    this.sure[n] = Math.max(this.sure[n], place + piece.length);
  }
  add(n, piece) {
    this.lanes[n] = Buffer.concat([this.lanes[n], piece]);
  }
  send(n, from) {
    const head = Buffer.alloc(5);
    head.writeUInt8(n);
    head.writeUInt32BE(from, 1);
    if (this.open) this.line.send(Buffer.concat([head, this.lanes[n].subarray(from)]));
  }
  async until(test) {
    while (!(this.open && test(this))) await new Promise((done) => setTimeout(done, 20));
  }
}

const fail = (why) => (console.log(why), process.exit(1));
setTimeout(() => fail('This takes too long.'), 120_000).unref();

// A practice school of our own, so that nobody else is disturbed.
const { key } = await json('POST', 'practice', {});
for (const site of ['teach', 'learn']) await json('POST', `${site}/practice`, { key });
const [mine, theirs] = [await json('GET', 'teach/home'), await json('GET', 'learn/home')];
const course = mine.courses.find(({ id }) => theirs.courses.some((one) => one.id === id && one.joined));
const { id } = await json('POST', 'teach/classes', { course: course.id, title: 'A class in a terminal', minutes: 10 });
// The words and the chalk are from a class that was prepared.
const script = await Promise.all(['board', 'voice'].map((lane) => file(`front/moon/${lane}`)));
const due = script.map(records);
await json('POST', `teach/classes/${id}/begin`);

const teacher = new Window('The teacher', 'teach', id);
const learner = new Window('The learner', 'learn', id);
function say(text) {
  const seconds = Math.max(0, Math.round((teacher.clock ? teacher.now() : 0) / 1000));
  console.log(`0:${String(seconds).padStart(2, '0')}  ${text}`);
}
await Promise.all([teacher, learner].map((window) => window.until(({ view }) => view)));
say(`The class begins: ${course.title}`);
const beat = setInterval(() => {
  due.forEach((all, n) => {
    const from = teacher.lanes[n].length;
    const next = all.filter(({ at, end }) => end > from && at <= teacher.now()).at(-1);
    if (!next) return;
    teacher.add(n, script[n].subarray(from, next.end));
    teacher.send(n, from);
  });
}, 40);

const question = 'Can we see it once more?';
const asked = ({ view }) => view.asked.some(([, one]) => one.text === question);
await learner.until(() => learner.now() > 2_000);
learner.line.send(JSON.stringify({ ask: question }));
await teacher.until(asked);
say(`The learner asks: ${question}`);
await teacher.until(() => teacher.now() > LONG);
clearInterval(beat);
await teacher.until(({ lanes, sure }) => lanes.every((lane, n) => lane.length === sure[n]));
if (!asked(teacher)) fail('The question is gone.');
teacher.line.send('"end"');
await Promise.all([teacher.over, learner.over]);
say('The bell rings');

const recording = await Promise.all(['board', 'voice'].map((lane) => file(`learn/classes/${id}/lane/${lane}`)));
recording.forEach((lane, n) => {
  if (!lane.length || !lane.equals(teacher.lanes[n]) || !lane.equals(learner.lanes[n])) fail('Not everybody has the same class.');
});
const [chalk, voice] = recording.map((lane) => lane.length);
console.log(`The teacher, the learner and the recording have the same ${chalk} bytes of chalk and ${voice} of voice.`);
process.exit(0);
