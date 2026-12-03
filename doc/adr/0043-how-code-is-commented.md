# 0043. How code is commented

Date: 2026-12-03.

## Context

Agents write the comments in this repository, and the owner reads them in a
diff. Two complaints kept alternating. After a rule asked for more
explanation, agents wrote long prose above simple functions and narrated the
code. After a rule asked for less, agents left dense code bare and cited the
rule's limits to do so. The parser of the rule language needs explanation at
nearly every helper, and a handler that maps fields needs none. A rule about
the amount of comments cannot serve both.

Under the rules that followed, the swing came back at the top of a body.
Walkthrough items restated the values, names and calls of their steps, such as
the bounds that a check enforces, and the owner marked them as too much prose.
The rule asked each item to say in full sentences what its step does, and agents
read that as a request to restate the step (owner, 2026-11-16).

The build stage also ran its own comment checks in the context that wrote the
code and reported them as clean. Nothing showed the owner that no check had
run.

## Decision

A function that needs it starts its body with a walkthrough. The walkthrough
opens with what the function does and how. Numbered steps follow. Each step says
in a sentence what it achieves at the level of the problem and leaves its
values, names and calls to the code. It adds a fact only where the code does not
show it, such as why the step exists or comes at its place (owner, 2026-11-16).
Each step has one back-reference in the code, a one-line comment with the step's
number and a few words at the first line of the step. The back-references appear
in ascending order, and a step may begin inside the block of the step before it.
Any other comment in a body is a note, which carries no number and sits directly
above the line it explains. A function that forwards, passes settings through or
maps fields one to one has no comment in its body (owner, 2026-11-14).

A comment is written for a senior engineer who reads a diff cold. That reader
knows the language, its standard library and the common algorithms by name.
The reader has no type hints, has not read the plan, the decision records or
the rest of the module, and does not know the terms the code defines (owner,
2026-11-14).

A fact sits where its scope is. A fact about a whole step, about the order of
the steps or about the approach goes in the walkthrough. A fact about one line
goes in a note at that line. Each fact is stated once. Numbers belong to
walkthroughs, and a list inside a note uses bullets (owner, 2026-11-14). A
comment gives one concrete case where it states a rule about values or where
the effect of a line is hard to see without one, and none where the line
already shows one. A byte offset appears only where the code computes a range
(owner, 2026-11-14 and 2026-12-03).

A plan sketches a function that needs a walkthrough with the walkthrough in
full and its back-references. The code carries at least the claims of its
sketch, except a claim that restates the values, names or calls of its step,
which the audit drops (owner, 2026-11-16). When the owner remarks on comments,
the plan stage rewrites every sketch the remark concerns (owner, 2026-11-14).

A script, the step check, checks the numbering of walkthroughs and
back-references in any language, in code and in the fenced code blocks of
Markdown. It also flags a comment that matches a pattern it is given. The build
and merge stages give it two patterns, which catch a path into the folder of
decision records and a who-decided mark, and run it on the whole of every file
a branch changed. The plan stage runs it on each plan without patterns, so on a
plan it checks the numbering only (owner, 2026-11-14).

The session that owns a change writes its comments and documents, from evidence
it can name, and it asks the owner where it has none. After its last code
commit, the build stage runs the step check. Then the cold read gives each part
of the change to a reader that has seen neither the plan nor the conversation,
and the reader lists where it had to stop and each walkthrough item that repeats
the code of its step (owner, 2026-11-16). It also lists each sentence of a doc
comment that it understood only after it had said the sentence to itself in
plainer words, and the session rewrites that sentence (owner, 2026-11-21). The
session closes each stop with a rename, a comment from evidence, a question to
the owner, or a decline with its reason. A second round of the cold read reads
what the session changed to close the stops. Then the audit checks the change
against the policy and reconciles it against the plan, and the session applies
or declines each finding. The build stage saves the answers of the readers and
of the audit beside the plan, outside the checkout. The guided review shows the
stops, the declines and the findings from those files (owner, 2026-11-14).

The cold read takes a change in parts of about 300 changed lines, and one
reader reads each part. A script lists the parts. It also lists the parts of
whole files given by path. A repair of existing code is read by path, so that a
reader also reads the functions that the repair left as they were (owner,
2026-11-15).

The guide to these rules is a skill that an agent loads once. It carries no
policy of this repository, and the root `AGENTS.md` holds that policy. The
step check is a script that the stages run as a command. The cold read and the
audit each run in a subagent of their own, which gets its whole task from the
text of its skill and has no tool that writes (owner, 2026-11-14).

## Rejected alternatives

A terse numbered list at the top of the body, with the reasons at the numbered
steps. The reader meets the approach in fragments, and the list cannot say why
the steps come in their order.

Limits on quantity, such as a share of comment lines or "two lines at most".
Agents cite such a limit to leave dense code bare, and a rule about the amount
of comments does not answer a complaint about their kind.

A cap on the length of a walkthrough item, such as one sentence at most. The
walkthrough of `parse` needs several facts per step that the code does not
show, and the owner took it as the model (owner, 2026-11-14). An item grows by
one sentence for each such fact instead.

Dropping the reader's stop at a value that it had to leave the function to find
out about, so that fewer stops ask for values. The notes at dense lines rest on
that stop, and the owner asked for more of them three times (owner, 2026-11-06
and 2026-11-14). The reader reports a walkthrough item that repeats its code
instead.

A comment only where a line raises "why?". Most places where a reader stops
raise "what does this do?": a closure, a destructured tuple, a chain of
combinators or arithmetic on indexes.

The step check as a crate run by `cargo test`. The check has to work for every
language and move with the skill to other repositories.

A cold agent that writes the missing comments. It does not know the reasons,
so it fills the gaps with an example at nearly every line, byte offsets and
paraphrases of the code, and some of what it writes is false.

The author judging its own gaps. The author already understands the code, so
it cannot see where a cold reader stops, and its pass leaves no trace the
owner can check.

One reader over a whole change. On a file of 1070 lines, one reader finds 9
to 11 of the 16 places the owner marked and reports almost nothing in its last
150 lines. Three readers on a third each find 15.

A cold read of a repair by its range alone. The range holds only the lines
that the repair changed. A function that the audit judges fine has no changed
line, so only the auditor reads it, and the auditor has read the rules and the
whole module.

One guide skill invoked with mode words for each check. The harness
loads a skill as text, and a second invocation of a loaded skill adds only a
note. An agent then carries out a mode in its head and leaves no output.

The audit as the check that a doc comment reads the way a colleague would say
it. The audit already reads the "Prose" rules, and it passed doc comments that
the owner then marked as reading like a paper (owner, 2026-11-21).

## Consequences

A file that does not follow these rules stays as it is until a branch changes
it. A branch that changes such a file brings the whole file under the numbering
rules, because the step check covers every file a branch changed.

The build stage starts one subagent per part in each reader round and one for
the audit, and its questions to the owner go out as one Inbox message per
issue. The first reader round of a repair starts one subagent per part of the
whole files under its paths, which are more parts than its changed lines
alone would give.

The step check cannot see a back-reference at the wrong line, a function that
needs a walkthrough and has none, or a comment that is false. The reader and
the audit are there for those.

The cold read and the audit rest on one behavior of the harness that its
documentation does not confirm: a command line inside a skill that runs in its
own subagent.
