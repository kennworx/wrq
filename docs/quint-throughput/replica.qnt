// A view-change-shaped replication model: records, variants, maps, lists and folds,
// the idioms of the ruex Quint models. `Replica.tla` is the same model written by hand in TLA+;
// both must find the same number of distinct states.
module replica {
  type Status = Normal | Changing
  type Msg =
    | Entry({ src: int, view: int, entry: int })
    | StartView({ src: int, view: int })
    | DoView({ src: int, view: int, log: List[int] })
    | NewView({ src: int, view: int, log: List[int] })
  type Replica = { view: int, status: Status, log: List[int] }
  type Vote = { src: int, view: int, log: List[int] }

  pure val NODES: Set[int] = 0.to(2)
  pure val QUORUM = 2
  pure val MAX_VIEW = 2
  pure val MAX_ENT = 2
  pure val MAX_LOST = 1

  var rep: int -> Replica
  var msgs: Set[Msg]
  var nent: int
  var nlost: int

  pure def primary(v: int): int = v % 3

  pure def votes(ms: Set[Msg], v: int): Set[Vote] =
    ms.fold(Set(), (acc, m) => match m {
      | DoView(d) => if (d.view == v) acc.union(Set(d)) else acc
      | _ => acc
    })

  action init = all {
    rep' = NODES.mapBy(_ => { view: 0, status: Normal, log: [] }),
    msgs' = Set(),
    nent' = 0,
    nlost' = 0,
  }

  action clientAppend(n: int): bool = {
    val r = rep.get(n)
    all {
      r.status == Normal,
      primary(r.view) == n,
      nent < MAX_ENT,
      rep' = rep.set(n, { ...r, log: r.log.append(nent) }),
      msgs' = msgs.union(Set(Entry({ src: n, view: r.view, entry: nent }))),
      nent' = nent + 1,
      nlost' = nlost,
    }
  }

  action timeout(n: int): bool = {
    val r = rep.get(n)
    val v = r.view + 1
    all {
      v <= MAX_VIEW,
      rep' = rep.set(n, { view: v, status: Changing, log: r.log }),
      msgs' = msgs.union(Set(StartView({ src: n, view: v }), DoView({ src: n, view: v, log: r.log }))),
      nent' = nent,
      nlost' = nlost,
    }
  }

  action startNewView(n: int): bool = {
    val r = rep.get(n)
    val ds = votes(msgs, r.view)
    val longest = ds.fold(0, (a, d) => if (d.log.length() > a) d.log.length() else a)
    val from = ds.filter(d => d.log.length() == longest).fold(3, (a, d) => if (d.src < a) d.src else a)
    val best = ds.filter(d => d.src == from).fold([], (a, d) => d.log)
    all {
      r.status == Changing,
      primary(r.view) == n,
      ds.size() >= QUORUM,
      rep' = rep.set(n, { view: r.view, status: Normal, log: best }),
      msgs' = msgs.union(Set(NewView({ src: n, view: r.view, log: best }))),
      nent' = nent,
      nlost' = nlost,
    }
  }

  action receive(n: int, m: Msg): bool = {
    val r = rep.get(n)
    match m {
      | Entry(a) => all {
          a.src != n,
          r.status == Normal,
          r.view == a.view,
          not(r.log.indices().exists(i => r.log[i] == a.entry)),
          rep' = rep.set(n, { ...r, log: r.log.append(a.entry) }),
          msgs' = msgs,
          nent' = nent,
          nlost' = nlost,
        }
      | StartView(s) => all {
          s.view > r.view,
          rep' = rep.set(n, { view: s.view, status: Changing, log: r.log }),
          msgs' = msgs.union(Set(DoView({ src: n, view: s.view, log: r.log }))),
          nent' = nent,
          nlost' = nlost,
        }
      | NewView(nv) => all {
          nv.src != n,
          nv.view >= r.view,
          not(nv.view == r.view and r.status == Normal),
          rep' = rep.set(n, { view: nv.view, status: Normal, log: nv.log }),
          msgs' = msgs,
          nent' = nent,
          nlost' = nlost,
        }
      | DoView(_) => all { false, rep' = rep, msgs' = msgs, nent' = nent, nlost' = nlost }
    }
  }

  action lose: bool = {
    nondet m = msgs.oneOf()
    all {
      nlost < MAX_LOST,
      rep' = rep,
      msgs' = msgs.exclude(Set(m)),
      nent' = nent,
      nlost' = nlost + 1,
    }
  }

  action step = any {
    lose,
    {
      nondet n = NODES.oneOf()
      any {
        clientAppend(n),
        timeout(n),
        startNewView(n),
        { nondet m = msgs.oneOf() receive(n, m) },
      }
    },
  }

  val NoDuplicates = NODES.forall(n => {
    val l = rep.get(n).log
    l.indices().forall(i => l.indices().forall(j => i != j implies l[i] != l[j]))
  })
  val ViewBounded = NODES.forall(n => rep.get(n).view <= MAX_VIEW)
}
