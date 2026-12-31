# Sabbura

A school whose classes are held at a blackboard. The teacher speaks and writes with chalk, and the learners see every line
while it is drawn. Whoever comes late sees the beginning a little faster until they are with the others. After the class
one can touch any line on the board and hear what was said while it was written.

This is the server, with everything that a school needs around its classes: courses, questions, tests, a timetable,
accounts and certificates. It is one program and one folder. The websites are in
[LMS-Live-Classes-FE](https://github.com/vaseem148/LMS-Live-Classes-FE). Sabbura is the Arabic word for a blackboard.

![Drawn with chalk: board, voice, guest and pictures are four lines that grow to the right until now. An app says how much of them it has, and gets the rest](docs/class.webp)

There is no video in it, and no second format for the recordings. What the teacher writes and says is added to the end of a
few files, with the time at which it happened. Whoever reads them at the end is live. Whoever reads them from the
beginning has come late, or listens a week later. An app that lost its line says how far it has got, and goes on from there.

## Try it without a browser

```
cargo run --release
```

and in a second terminal, with Node 22:

```
node scripts/class.mjs
```

The script is a teacher who gives a class of twenty seconds, and a learner in it. Kill the server after eight seconds, and
start it again:

```
0:00  The class begins: The moon and the sky
0:02  The learner asks: Can we see it once more?
0:08  The teacher has lost the line
0:08  The learner has lost the line
0:10  The learner is back
0:10  The teacher is back
0:20  The bell rings
The teacher, the learner and the recording have the same 2931 bytes of chalk and 50888 of voice.
```

For the websites, build the other repository and name its folder: `WEB_DIR=../LMS-Live-Classes-FE/dist`. Then
<http://localhost:4029> is everything. The remaining settings are in [.env.example](.env.example).

## Three doors

| Website                                 | Practice account | Behind the door                                                            |
| --------------------------------------- | ---------------- | -------------------------------------------------------------------------- |
| [/learn](http://localhost:4029/learn)   | `noor.rahman`    | Classes, lessons, the questions of the day, tests and certificates         |
| [/teach](http://localhost:4029/teach)   | `mariam.haddad`  | The board, votes, the place where they stopped following, lessons to write |
| [/office](http://localhost:4029/office) | `office`         | Accounts, the timetable, every certificate that was given out              |

The password is `chalk-and-sponge` everywhere, until `OFFICE_PASSWORD` says something else. Then nobody can look around any
more, and the accounts that came with the school have lost theirs.

Nobody signs up. The office pastes a list of names, and gets a slip for each of them to print and cut: an ID, a first
password, and a square for the camera of a phone. The server says these passwords once and keeps only the hash, and whoever
comes in with one has to choose their own before anything else. A forgotten one is replaced in the same way.

- Passwords are kept as argon2id. An ID that nobody has takes as long to refuse as a wrong password, and after ten wrong
  ones within ten minutes the door stays shut for that ID and that address.
- A browser gets a cookie that no script can read, another one for each website. The server keeps the SHA-256 of it.
- A new password signs out every other browser. A closed account is out at once, also in the middle of a class.

Whoever has no account can open a school of their own at `/practice`. It has sixty learners with three weeks behind them,
and they behave like some: when a visitor stands at the board, they come in, vote, lose the thread, ask, and say something
when they get the word. After three days without a visit such a school is thrown away.

## A class is a few files that only grow

[lane.rs](core/src/lane.rs) is the whole format: a row of records, each with its length, its kind, the milliseconds since
the last one, and what happened. A class has a lane for the chalk, one for the teacher's voice, one for a learner who has
the word, and one for pictures that hang on the board. A fifth one stays on the server. It has everything that the room
does, votes, questions and raised hands, and every app is told only what it may see of that.

A line into the class begins with four numbers, how much of each lane the app has, and the server sends what comes after
them. The teacher's app does the same thing the other way round. It keeps what it has sent until the server says that it
stands in the file. So there is one way for all of these:

- somebody who comes late, or opens the class on a second device,
- a phone in a tunnel, or a server that was killed,
- the recording. It is there when the bell rings, because nothing has to be made out of the class first.

A lane has one pen. When a teacher goes on writing on a tablet, the tablet gets it, and the laptop shows where it is.

One hour like those in `data/classes` is 8 MB: 7 of voice, in Opus and without the pauses, and less than one of chalk.

## A thousand learners

`cargo run --release -p sabbura-server --example crowd` holds a class with a teacher who writes and speaks without a pause.
These are the milliseconds from the teacher's device to the learners' devices, with the server and all of the learners on
one laptop (Ryzen 7 5825U), so there is no network in them:

|                                             | Half of the time | 95 % | 99 % | Worst |
| ------------------------------------------- | ---------------: | ---: | ---: | ----: |
| 1,000 learners, 1.1 million pieces in 25 s  |               12 |   23 |   40 |   143 |
| while 200 more come in, twenty minutes late |               15 |   29 |   56 |    80 |
| while 200 lines break, again and again      |               18 |   35 |   54 |   353 |

The server needs 32 MB of memory for it, and 1.4 of the eight cores. Those who come twenty minutes late get 2.7 MB each: half
of them have it after 0.02 seconds, the last one after 0.13. After 1,904 broken lines the teacher, the files and all 1,400
learners have the same 2,869,747 bytes.

## Votes in two rounds

First everybody votes alone, and nobody is told how the others have voted. Then the server puts learners together who
disagree, in twos and threes so that nobody is left over, and they tell each other why. Then the same question comes again,
and the teacher sees both rounds side by side. This is called peer instruction, and comes from the physics lectures of Eric
Mazur.

A learner can also say "I am lost" with one tap. The others do not notice. The teacher sees the place on the board glow at
which it happened, and after the class a list of these places, each of them with a button to hear what was said there.

## Who has heard what

A certificate takes all the lessons, 70 points in the final test, and 80 % of every class. The office can set both numbers
for each course. It does not matter whether somebody was there, came late, or listened afterwards at twice the speed.

For every learner and class the server keeps one bit for each second. An app tells which seconds it has played, and gets
them written down as long as there was time enough to play them: 2.5 seconds of class for one on the clock, and no more.

## Questions that come back

Every question that a learner has answered comes back shortly before it would be forgotten: after a few days, then after
weeks, and soon when the answer was wrong. [memory.rs](core/src/memory.rs) uses FSRS 4.5 for this, and asks again when nine
of ten would still know it. There are seven kinds of questions: one right option, several, a number with a unit, a word, an
order, pairs, and a place on a wall chart. The right answer never leaves the server before somebody has answered.

A teacher may change a question at any time. If it still asks the same thing, the learners keep what they have. If the
right answer is another one now, it begins again for everybody.

## A timetable that refuses a clash

Nobody can teach in two rooms at once, and nobody can listen in two either. When the office moves a class, the answer says who
would be kept away from what (the teacher, or six learners who are also in the other course), and the next half hours at
which nobody is.

## Certificates

Everything that stands on the paper stands in the square on it as well, together with a signature (Ed25519). A browser that
has been on `/check` once has the public key of the school, and can check a certificate in a cellar without a network. In the
load run above 10,000 forged ones are tried, with one letter changed, two of them put together, cut off, or with better marks
and the signature of somebody else. None of them passes, and one check takes 83 µs.

Only one thing has to be asked: whether the office has taken it back later. That is `GET /api/check/{number}`.

The key is made with the first start, and lies next to the database as `signing.key`. It belongs into every backup: a school
that has lost it gets a new one, and its old certificates are not genuine any more.

## Talking to it

This opens the class that is on, and prints what comes in:

```js
const server = "http://localhost:4029";
const enter = await fetch(`${server}/api/learn/enter`, {
  method: "POST",
  headers: { "content-type": "application/json" },
  body: JSON.stringify({ login: "noor.rahman", password: "chalk-and-sponge" }),
});
const cookie = enter.headers.getSetCookie()[0].split(";")[0];
const { on } = await fetch(`${server}/api/learn/home`, { headers: { cookie } }).then((answer) => answer.json());

const line = new WebSocket(`${server.replace("http", "ws")}/api/learn/classes/${on[0].id}/live`, {
  headers: { cookie },
});
line.binaryType = "arraybuffer";
line.onopen = () => line.send(JSON.stringify({ from: [0, 0, 0, 0] }));
line.onmessage = ({ data }) => {
  if (typeof data === "string") return console.log(JSON.parse(data));
  const [lane] = new Uint8Array(data);
  const place = new DataView(data).getUint32(1);
  console.log(["board", "voice", "guest", "pictures"][lane], "from", place, "to", place + data.byteLength - 5);
};
```

A learner sends `{"hand":true}`, `"lost"`, `{"ask":"…"}`, `{"pick":2}` and `{"say":"…"}`, and `{"heard":[60,70]}` for the seconds
that were played. The teacher's app sends pieces of a lane in the same form in which they come out: one byte for the lane, four
for the place, and the records.

| Request                                    |                                                                           |
| ------------------------------------------ | ------------------------------------------------------------------------- |
| `POST /api/{site}/enter`, `…/leave`        | In and out. The site is `learn`, `teach` or `office`                      |
| `GET /api/{site}/home`                     | The first page: classes, courses, and what has to be done                 |
| `GET /api/{site}/classes/{id}/live`        | The line into a class                                                     |
| `GET /api/{site}/classes/{id}/lane/board`  | A whole lane, when the class is over                                      |
| `POST /api/learn/questions/{id}`           | An answer. Back comes what it is worth, and when the question comes again |
| `GET /api/learn/review`                    | The questions of the day                                                  |
| `POST /api/learn/courses/{id}/test`        | Ten questions in twenty minutes                                           |
| `POST /api/learn/courses/{id}/certificate` | The certificate, if everything is there                                   |
| `POST /api/teach/classes/{id}/begin`       | Opens the door. `/api/teach/lessons` and `…/questions` write the course   |
| `POST /api/office/people`                  | Accounts from a list of names. The answer has the first passwords         |
| `GET /api/office/free`                     | When a class could be held without keeping anybody away                   |
| `GET /api/check/{number}`                  | A certificate, and whether it was taken back                              |

## What it does not do

- There is no camera. One hears the teacher and sees the chalk, and pictures, wall charts or a shared screen can hang on the
  board.
- It sends no e-mails. Whoever has forgotten the password goes to the office.
- It is one process on one machine. The numbers above say how far that goes, and there is no way to use a second one.
- "Stands in the file" means that the operating system has it. When the program is killed nothing is lost. When the power
  fails, the last moments can be.
- The four classes that are always on are recordings. Their voices are synthetic, and so are the learners in them.

## The code

`core` is the class without a network: [lane.rs](core/src/lane.rs), [room.rs](core/src/room.rs) with everything that people do in
it, and one file each for votes and marks, memory, the timetable, certificates and the played learners. `server` has the lines
([live.rs](server/src/live.rs)), the classes that are on ([hub.rs](server/src/hub.rs)), a file for each website, and SQLite.

```
cargo test --workspace
cargo run --release -p sabbura-server --example crowd
docker build -t sabbura . && docker run -p 4029:4029 -v sabbura:/data sabbura
```

[The tests](server/tests/restart.rs) kill the server in the middle of a class, and so does the CI, with the container.

MIT, see [LICENSE](LICENSE).
