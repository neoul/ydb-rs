// libydbx for C++17: classes on the C functions of ydbx.h (docs/ffi-design.md).
//
// A failure is an exception. Objects free what they hold. One thread uses a Peer at a
// time. A Peer that was moved from refuses each call with Invalid.
//
// Two ways to get events: poll() gives a list, or serve() calls a Callback for each event
// (docs/callback-design.md). A Callback cannot call a function that waits for the hub: it
// gets InCallback. It can call start(), respond() and the other functions that do not wait.
#ifndef YDBX_HPP
#define YDBX_HPP

#include <chrono>
#include <cstdint>
#include <exception>
#include <functional>
#include <map>
#include <memory>
#include <optional>
#include <stdexcept>
#include <string>
#include <utility>
#include <vector>

#include "ydbx.h"

namespace ydbx {

// A failure. `code` and the error fields are set for what the hub refused.
struct Error : std::runtime_error {
    explicit Error(const ydbx_error &e)
        : std::runtime_error(what_of(e)), status(e.status), code(text(e.code)),
          error_tag(text(e.error_tag)), error_app_tag(text(e.error_app_tag)),
          error_path(text(e.error_path)) {}
    Error(ydbx_status s, const std::string &message) : std::runtime_error(message), status(s) {}

    ydbx_status status;
    std::string code, error_tag, error_app_tag, error_path;

private:
    static std::string text(const char *s) { return s ? s : ""; }
    static std::string what_of(const ydbx_error &e) {
        std::string what = text(e.message);
        if (e.code)
            what += " (" + std::string(e.code) + ")";
        return what;
    }
};

struct Remote : Error { using Error::Error; };
struct Timeout : Error { using Error::Error; };
struct NotConnected : Error { using Error::Error; };
struct Invalid : Error { using Error::Error; };
struct Failed : Error { using Error::Error; };
struct Panic : Error { using Error::Error; };
// A callback of ydbx_serve cannot call the function. The header does not use callbacks.
struct InCallback : Error { using Error::Error; };
// The send queue of the peer is full. The connection is there: try again later.
struct QueueFull : Error { using Error::Error; };

namespace detail {

// The library that the program loads has the ABI version `got`, and this header is for
// `want`. With another version, the structures do not have the same members.
inline void check_abi(std::uint32_t got, std::uint32_t want) {
    if (got != want)
        throw Failed(YDBX_FAILED, "libydbx has the ABI version " + std::to_string(got) +
                                      ", and this header is for " + std::to_string(want));
}

inline void check(ydbx_status status) {
    if (status == YDBX_OK)
        return;
    const ydbx_error &e = *ydbx_last_error();
    switch (status) {
    case YDBX_REMOTE: throw Remote(e);
    case YDBX_TIMEOUT: throw Timeout(e);
    case YDBX_NOT_CONNECTED: throw NotConnected(e);
    case YDBX_INVALID: throw Invalid(e);
    case YDBX_PANIC: throw Panic(e);
    case YDBX_IN_CALLBACK: throw InCallback(e);
    case YDBX_QUEUE_FULL: throw QueueFull(e);
    default: throw Failed(e);
    }
}

// A string for C. A zero byte would cut it.
inline const char *c(const std::string &s) {
    if (s.find('\0') != std::string::npos)
        throw Invalid(YDBX_INVALID, "a string for the library cannot hold a zero byte");
    return s.c_str();
}

inline const char *c(const std::optional<std::string> &s) { return s ? c(*s) : nullptr; }

inline std::string text(const char *s) { return s ? s : ""; }

inline std::optional<std::string> optional(const char *s) {
    if (!s)
        return std::nullopt;
    return std::string(s);
}

template <class T, void (*Free)(T *)> struct Deleter {
    void operator()(T *p) const { Free(p); }
};
template <class T, void (*Free)(T *)> using Owned = std::unique_ptr<T, Deleter<T, Free>>;

} // namespace detail

enum class OnLost { Remove, Stale, Keep };
// The state of an owner at its path: it waits behind another owner, or it is the first.
// None: the event is not of the kind Owner.
enum class OwnerState { None, Waiting, First };
// None changes nothing, and the node must exist (RFC 6241 §7.2).
enum class Op { Merge, Replace, Create, Delete, Remove, None };
enum class Kind {
    Change, Event, Stale, Synced, Call, Cancelled, Error, Reply, Lost, Connected, Owner,
    // The hub asks an owner for its data of now at `paths`: respond() with one tree from the
    // root as YAML, without it if the owner has no data, or respond_error().
    // `initial` is true when the owner registers and when it becomes the active peer of its
    // group. The data replaces what the hub has at the paths. The paths are closed for the
    // other peers until the hub has the answer, and Loaded tells the result. After the peer
    // connected again, `yaml` is the data that the peer held at the paths before the loss
    // (docs/owner-load-design.md).
    // `initial` is false when another peer reads the path. Only an owner with `refresh` gets
    // it (docs/pull-read-design.md).
    Get,
    // A change at the path of an owner, before the datastore has it (docs/transaction-design.md).
    Check, // say if the change is good, and change nothing: respond() or respond_error()
    Apply, // apply the change, then respond()
    // After Lost: the connection is there again, and the hub refused a registration of the
    // peer. No Connected comes. The connection works (docs/reconnect-design.md).
    RestoreFailed,
    // The result of a Get with `initial` in the hub. `code` and `message` are empty if the hub has the
    // data. With a code, the paths stay closed for a change of another peer.
    Loaded
};
enum class DeltaOp { Created, Modified, Deleted };
enum class RequestKind {
    Register, Unregister, Lock, Unlock, Commit, Discard, Validate, Edit, Event, Get, Call,
    ListPeers
};

struct Options {
    std::chrono::milliseconds lease{0}; // 0: the hub decides
    std::chrono::milliseconds connect_timeout{5000};
    std::size_t max_frame = 0; // 0: 16 MiB
    // The peer connects again after the connection is lost. It registers again, and
    // writes the data of its owners again from its local data. poll() gives
    // the events Kind::Lost and Kind::Connected.
    bool reconnect = false;
    // The most bytes that wait to go to the hub (0: 128 MiB). A request that does not fit
    // throws QueueFull.
    std::size_t send_queue = 0;
};

struct Change {
    Op op;
    std::string path;
    std::optional<std::string> yaml; // none for Delete, Remove and None
};

// One entry of a change that an owner examines or applies: a leaf, an entry of a leaf-list
// or of a list, or a container with presence.
struct Delta {
    DeltaOp op;
    std::string path;                  // the full path of the entry
    std::optional<std::string> old_yaml; // the value before the change. None for Created
    std::optional<std::string> new_yaml; // the value after the change. None for Deleted
};

struct Content {
    std::optional<std::string> yaml; // none: nothing at the path
    std::vector<std::string> stale;
    std::string version;
    // The paths whose owner gave no fresh data for this get (docs/pull-read-design.md).
    std::vector<std::string> unrefreshed;
};

struct Datastore {
    std::string name;
    std::optional<std::string> schema;
    std::string content;
    std::optional<std::string> config_from;
    std::string message_defaults;
    std::optional<std::string> commit_to;
};

// One registration of a peer, as Peer::list_peers gives it.
struct RegistrationSummary {
    std::uint64_t reg = 0;
    std::string datastore;
    std::vector<std::string> paths; // one path, or the paths of an owner with more than one
    bool subscriber = false;
    bool owner = false;
    // The requests that the owner answers because it names them.
    bool handle_call = false;
    bool handle_check = false;
    std::int64_t priority = 0; // of the owner. 0 without the role owner
    // The least time between two Kind::Get for a read. 0: the hub does not ask the owner.
    std::chrono::milliseconds refresh{0};
};

struct PeerSummary {
    std::string id, name;
    std::string transport;
    std::map<std::string, std::string> info;
    std::vector<RegistrationSummary> registrations; // what the peer does
};

// What a peer does at a path: the argument of register_() (docs/register-design.md). The
// default has no role. Start from as_subscriber() or as_owner().
struct Registration {
    bool subscriber = false; // the peer gets what changes at the path, which can be a pattern
    bool owner = false;      // the peer writes the data at the path and below it
    // The requests that an owner answers if it names them. Each owner answers two more,
    // and they have no name here. Kind::Get: give the data of the paths. Kind::Apply:
    // apply a change of another peer at the paths, or take it back
    // (docs/owner-load-design.md).
    bool handle_call = false; // Kind::Call: a call at the path or below it
    // The owner gets a change of another peer at its path before each owner applies it
    // (docs/transaction-design.md).
    bool handle_check = false; // Kind::Check: say if a change at the path is good
    // The order of apply between the owners of one change: the higher priority comes first.
    std::int64_t priority = 0;
    OnLost on_lost = OnLost::Stale; // what the hub does with the data of a lost owner
    // An owner: a read of another peer asks for the data of now with Kind::Get, at most once
    // in this time (docs/pull-read-design.md). 0: the hub does not ask at a read.
    std::chrono::milliseconds refresh{0};
    bool initial = true; // a subscriber: the content of now comes first, then Synced
    // A subscriber with `initial`: the peer keeps what the pattern matches, for read().
    bool local = true;
    // More paths of the registration. An owner can also have `[key=*]` and `*` in a path. It
    // owns the nodes that its paths match, and for a change it gets only those that change.
    // A subscriber gets the changes of each path.
    std::vector<std::string> more_paths{};
    // An owner: the peers with the same group are copies of one program. One path has the
    // owners of one group only. Empty: the peer is a group of its own.
    std::string group{};

    static Registration as_subscriber() {
        Registration r;
        r.subscriber = true;
        return r;
    }
    static Registration as_owner(std::int64_t priority = 0) {
        Registration r;
        r.owner = true;
        r.priority = priority;
        return r;
    }
    // The registration for the C library. It is valid while this object is.
    ydbx_registration c() const {
        if (refresh.count() < 0)
            throw Invalid(YDBX_INVALID, "`refresh` must be 0 or more");
        static const char *const names[] = {"remove", "stale", "keep"};
        ydbx_registration r{};
        r.roles = (subscriber ? YDBX_ROLE_SUBSCRIBER : 0u) | (owner ? YDBX_ROLE_OWNER : 0u);
        r.handles = (handle_call ? YDBX_HANDLE_CALL : 0u) |
                    (handle_check ? YDBX_HANDLE_CHECK : 0u);
        r.priority = priority;
        r.on_lost = names[static_cast<int>(on_lost)];
        r.flags = (initial ? 0u : YDBX_REG_NO_INITIAL) | (local ? 0u : YDBX_REG_NO_LOCAL);
        r.refresh_ms = static_cast<std::uint64_t>(refresh.count());
        more_.clear();
        for (const std::string &p : more_paths)
            more_.push_back(p.c_str());
        r.more_paths = more_.empty() ? nullptr : more_.data();
        r.more_path_count = more_.size();
        r.group = group.empty() ? nullptr : group.c_str();
        return r;
    }
    // The pointers of more_paths for c(). A program does not use it.
    mutable std::vector<const char *> more_{};
};

// The data of the paths of a registration before and after a change that its owner examines
// or applies, each as one tree from the root. nullopt is no data. Peer::trees() gives it.
struct Trees {
    std::optional<std::string> old_yaml, new_yaml;
};

// A request that does not block. ydbx.h says which members each kind uses.
struct Request {
    RequestKind kind;
    std::string datastore{}, path{};
    std::optional<std::string> yaml{}, name{}, if_version{};
    Registration registration{}; // of Register
    std::vector<Change> changes{};
    bool ignore_not_owner = false;
    std::uint64_t reg = 0; // of Unregister
    // Get and Call: none is 5 s. Edit and Commit: the time that the owners have to examine
    // and to apply the change, and none is the time of the hub.
    std::optional<std::chrono::milliseconds> timeout{};
};

// The reply to a Request.
struct Reply {
    std::optional<Error> error;     // none: the request did what it says
    std::optional<Content> content; // of Get
    std::optional<std::string> yaml; // of Call
    std::vector<PeerSummary> peers; // of ListPeers
    bool ok() const { return !error; }
};

// A registration that is not restored after the peer connected again: the hub refused it.
// The peer does not have it now, and its Callback gets no more events.
struct RestoreFailure {
    std::uint64_t reg;           // the number of the registration
    std::string datastore, path; // of the registration
    std::string code;            // the error code of the hub, or "timeout"
    std::string message;
};

// What arrived. `kind` says which members are set (ydbx_event_kind of ydbx.h).
struct Event {
    Kind kind = Kind::Synced;
    std::uint64_t reg = 0; // the number of the registration
    std::uint64_t id = 0;
    std::chrono::milliseconds timeout{0};
    std::string from, datastore, path;
    std::optional<std::string> yaml;
    std::string code, message;
    std::optional<ydbx::Reply> reply; // of Kind::Reply
    OwnerState state = OwnerState::None; // of Kind::Owner, for `path` in `datastore`
    // of Kind::Change: `yaml` is a part of a change that is too large for one message, and
    // the next part comes after it. The change is complete with the first event that has
    // false here.
    bool more = false;
    // of Kind::Check and Kind::Apply: the differences of the nodes that the paths of the
    // registration match. Before the answer, Peer::trees() gives the data of the paths
    // before and after the change. If a change fails at another owner, a second Kind::Apply
    // has `back` and each difference the other way.
    std::vector<Delta> deltas{};
    bool back = false;
    // of Kind::RestoreFailed: the registrations that are not restored.
    std::vector<RestoreFailure> failures{};
    // of Kind::Loaded: what the check of the whole datastore found with the data of the
    // owner. The hub has the data.
    std::vector<std::string> warnings{};
    // of Kind::Get: true if the hub asks for the first data of the registration, and the
    // paths that the hub asks for.
    bool initial = false;
    std::vector<std::string> paths{};
};

class Peer;

// A function that serve() calls for an event: the Peer that serves it, and the event. An
// exception of it comes out of serve().
using Callback = std::function<void(Peer &, const Event &)>;

namespace detail {

inline Content content(const ydbx_content &c) {
    return {optional(c.yaml), {c.stale, c.stale + c.stale_count}, text(c.version),
            {c.unrefreshed, c.unrefreshed + c.unrefreshed_count}};
}

inline std::vector<PeerSummary> peers(const ydbx_peers &found) {
    std::vector<PeerSummary> list;
    for (std::size_t i = 0; i < found.count; i++) {
        const ydbx_peer_summary &p = found.items[i];
        PeerSummary s{p.id, p.name, p.transport, {}, {}};
        for (std::size_t k = 0; k < p.info_count; k++)
            s.info.emplace(p.info[k].name, p.info[k].value);
        for (std::size_t k = 0; k < p.registration_count; k++) {
            const ydbx_registration_summary &r = p.registrations[k];
            RegistrationSummary one;
            one.reg = r.reg;
            one.datastore = r.datastore;
            one.paths.assign(r.paths, r.paths + r.path_count);
            one.subscriber = (r.roles & YDBX_ROLE_SUBSCRIBER) != 0;
            one.owner = (r.roles & YDBX_ROLE_OWNER) != 0;
            one.handle_call = (r.handles & YDBX_HANDLE_CALL) != 0;
            one.handle_check = (r.handles & YDBX_HANDLE_CHECK) != 0;
            one.priority = r.priority;
            one.refresh = std::chrono::milliseconds(r.refresh_ms);
            s.registrations.push_back(std::move(one));
        }
        list.push_back(std::move(s));
    }
    return list;
}

inline Reply reply(const ydbx_reply &r) {
    Reply out;
    if (r.status != YDBX_OK)
        out.error = Error(*r.error);
    if (r.content)
        out.content = content(*r.content);
    out.yaml = optional(r.yaml);
    if (r.peers)
        out.peers = peers(*r.peers);
    return out;
}

inline Event event(const ydbx_event &e) {
    Event out{static_cast<Kind>(e.kind), e.reg, e.id, std::chrono::milliseconds(e.timeout_ms),
              text(e.from), text(e.datastore), text(e.path), optional(e.yaml), text(e.code),
              text(e.message), std::nullopt, static_cast<OwnerState>(e.state), e.more != 0};
    if (e.reply)
        out.reply = reply(*e.reply);
    out.back = e.back != 0;
    for (std::size_t i = 0; i < e.delta_count; i++) {
        const ydbx_delta &d = e.deltas[i];
        out.deltas.push_back({static_cast<DeltaOp>(d.op), text(d.path), optional(d.old_yaml),
                              optional(d.new_yaml)});
    }
    for (std::size_t i = 0; i < e.failure_count; i++) {
        const ydbx_restore_failure &f = e.failures[i];
        out.failures.push_back({f.reg, text(f.datastore), text(f.path), text(f.code),
                                text(f.message)});
    }
    for (std::size_t i = 0; i < e.warning_count; i++)
        out.warnings.push_back(text(e.warnings[i]));
    out.initial = e.initial != 0;
    out.paths.assign(e.paths, e.paths + e.path_count);
    return out;
}

struct Callbacks;

// A Callback, as the C library has it: its address is the `arg` of the C function.
struct Slot : std::enable_shared_from_this<Slot> {
    Callbacks *state = nullptr;
    Callback f; // empty: the Callback of the peer gets the event
    bool of_peer = false;
};

// The Callbacks of one Peer. It keeps a Callback while the C library can call it, so it
// follows the routes of the C library (ydbx/src/serve.rs).
struct Callbacks {
    Peer *owner = nullptr;
    bool serving = false;
    bool closed = false; // a Callback destroyed the Peer
    std::exception_ptr error;
    std::shared_ptr<Slot> peer;
    struct Started {
        std::shared_ptr<Slot> slot;
        RequestKind kind;
        std::uint64_t reg;
    };
    std::map<std::uint64_t, Started> started;
    // The Callback of each registration that has one.
    std::map<std::uint64_t, std::shared_ptr<Slot>> regs;
    std::map<std::pair<std::string, std::uint64_t>, std::shared_ptr<Slot>> calls;
    // The C library finds the routes of all events before the first Callback. So a route
    // that a Callback removes stays until serve() returns.
    std::vector<std::shared_ptr<Slot>> dropped;

    std::shared_ptr<Slot> slot(Callback f, bool of_peer = false) {
        auto s = std::make_shared<Slot>();
        s->state = this;
        s->f = std::move(f);
        s->of_peer = of_peer;
        return s;
    }
    void drop(std::shared_ptr<Slot> s) {
        if (s && serving)
            dropped.push_back(std::move(s));
    }
    // The registration `reg` ended, or the hub refused it.
    void forget(std::uint64_t reg) {
        auto it = regs.find(reg);
        if (it != regs.end()) {
            drop(std::move(it->second));
            regs.erase(it);
        }
    }
    // An answer to a call, a get, a check or an apply was sent, or it was cancelled.
    void answered(const std::string &from, std::uint64_t id) {
        auto it = calls.find({from, id});
        if (it != calls.end()) {
            drop(std::move(it->second));
            calls.erase(it);
        }
    }
    void start(std::uint64_t id, const Request &r, std::shared_ptr<Slot> s) {
        if (r.kind == RequestKind::Register && s)
            regs[id] = s;
        if (s)
            started[id] = {std::move(s), r.kind, r.reg};
    }
    // Keep the routes as the C library does. `to` is the Slot that the C library called,
    // or null for an event of poll().
    void route(const Event &e, Slot *to) {
        switch (e.kind) {
        case Kind::Call:
        case Kind::Check:
        case Kind::Apply:
            if (to) {
                if (!to->of_peer)
                    calls[{e.from, e.id}] = to->shared_from_this();
            } else if (auto c = regs.find(e.reg); c != regs.end()) {
                // the hub tells the registration of the owner
                calls[{e.from, e.id}] = c->second;
            }
            break;
        case Kind::Cancelled: answered(e.from, e.id); break;
        case Kind::Reply: {
            auto it = started.find(e.id);
            if (it == started.end())
                break;
            Started s = std::move(it->second);
            started.erase(it);
            const bool ok = e.reply && e.reply->ok();
            if (s.kind == RequestKind::Register && !ok)
                forget(e.id);
            else if (s.kind == RequestKind::Unregister && ok)
                forget(s.reg);
            drop(std::move(s.slot));
            break;
        }
        default: break;
        }
    }
};

// The C function of each Slot. No exception goes into the C library: serve() throws the
// first one again, and the other events of that serve() get no Callback.
inline void serve_event(ydbx_peer *, const ydbx_event *raw, void *arg) noexcept {
    Slot *to = static_cast<Slot *>(arg);
    Callbacks *s = to->state;
    try {
        const Event e = event(*raw);
        s->route(e, to);
        if (s->error || s->closed)
            return;
        if (to->f)
            to->f(*s->owner, e);
        else if (s->peer && s->peer->f)
            s->peer->f(*s->owner, e);
    } catch (...) {
        if (!s->error)
            s->error = std::current_exception();
    }
}

inline std::vector<ydbx_change> changes(const std::vector<Change> &from) {
    std::vector<ydbx_change> list;
    list.reserve(from.size());
    for (const Change &change : from)
        list.push_back({static_cast<int>(change.op), c(change.path), c(change.yaml)});
    return list;
}

} // namespace detail

// A connection to the hub.
class Peer {
public:
    Peer(const std::string &addr, const std::string &name, const Options &options = {})
        : state_(new detail::Callbacks) {
        state_->owner = this;
        detail::check_abi(ydbx_abi_version(), YDBX_ABI_VERSION);
        ydbx_options o;
        ydbx_options_init(&o, detail::c(name));
        o.lease_ms = static_cast<std::uint64_t>(options.lease.count());
        o.connect_timeout_ms = static_cast<std::uint32_t>(options.connect_timeout.count());
        o.max_frame = options.max_frame;
        o.reconnect = options.reconnect;
        o.send_queue = options.send_queue;
        ydbx_peer *peer = nullptr;
        detail::check(ydbx_connect(detail::c(addr), &o, &peer));
        peer_.reset(peer);
    }
    Peer(Peer &&other) noexcept
        : state_(std::move(other.state_)), peer_(std::move(other.peer_)) {
        if (state_)
            state_->owner = this;
    }
    Peer &operator=(Peer &&other) noexcept {
        if (this != &other) {
            release();
            state_ = std::move(other.state_);
            peer_ = std::move(other.peer_);
            if (state_)
                state_->owner = this;
        }
        return *this;
    }
    // A Callback can destroy its Peer. The peer closes when serve() returns.
    ~Peer() { release(); }

    // The fd for an event loop. When it is readable, call poll().
    int fd() const { return ydbx_fd(open()); }
    // True if the peer has a connection and its state is there. With `reconnect` it is
    // false between the events Kind::Lost and Kind::Connected.
    bool connected() const { return ydbx_connected(open()) != 0; }
    std::string id() const { return ydbx_id(open()); }
    std::string hub_id() const { return ydbx_hub_id(open()); }
    std::chrono::milliseconds lease() const {
        return std::chrono::milliseconds(ydbx_lease_ms(open()));
    }

    // Register at `path`. The number that comes back tags the events of the registration,
    // and unregister() takes it. With `owner`, the peer writes the data at `path` and below
    // it. With `subscriber`, the peer gets what changes at `path`, which can be a pattern.
    // (`register` is a word of the language, so the name has `_`.)
    std::uint64_t register_(const std::string &datastore, const std::string &path,
                            const Registration &registration) {
        const ydbx_registration r = registration.c();
        std::uint64_t reg = 0;
        detail::check(
            ydbx_register(peer_.get(), detail::c(datastore), detail::c(path), &r, &reg));
        return reg;
    }
    // End a registration. What happens to the data of an owner is its on_lost.
    void unregister(std::uint64_t reg) {
        detail::check(ydbx_unregister(peer_.get(), reg));
        state_->forget(reg);
    }
    void lock(const std::string &datastore) {
        detail::check(ydbx_lock(peer_.get(), detail::c(datastore)));
    }
    void unlock(const std::string &datastore) {
        detail::check(ydbx_unlock(peer_.get(), detail::c(datastore)));
    }
    // With `timeout`, the owners have that time to examine and to apply the change. None
    // is the time of the hub (docs/transaction-design.md).
    void commit(const std::string &candidate,
                std::optional<std::chrono::milliseconds> timeout = std::nullopt) {
        detail::check(ydbx_commit_within(peer_.get(), detail::c(candidate), limit(timeout)));
    }
    void discard(const std::string &candidate) {
        detail::check(ydbx_discard(peer_.get(), detail::c(candidate)));
    }
    void validate(const std::string &datastore) {
        detail::check(ydbx_validate(peer_.get(), detail::c(datastore)));
    }

    void merge(const std::string &datastore, const std::string &path, const std::string &yaml,
               bool ignore_not_owner = false) {
        detail::check(ydbx_merge(peer_.get(), detail::c(datastore), detail::c(path),
                                 detail::c(yaml), flags(ignore_not_owner)));
    }
    // `delete` is a word of C++
    void erase(const std::string &datastore, const std::string &path) {
        detail::check(ydbx_delete(peer_.get(), detail::c(datastore), detail::c(path)));
    }
    void remove(const std::string &datastore, const std::string &path) {
        detail::check(ydbx_remove(peer_.get(), detail::c(datastore), detail::c(path)));
    }
    // All changes apply, or none. With `if_version`, only at that version. With `timeout`,
    // the owners have that time to examine and to apply the change. None is the time of the
    // hub (docs/transaction-design.md).
    void edit(const std::string &datastore, const std::vector<Change> &changes,
              const std::optional<std::string> &if_version = std::nullopt,
              bool ignore_not_owner = false,
              std::optional<std::chrono::milliseconds> timeout = std::nullopt) {
        const std::vector<ydbx_change> list = detail::changes(changes);
        detail::check(ydbx_edit_within(peer_.get(), detail::c(datastore), list.data(),
                                       list.size(), detail::c(if_version),
                                       flags(ignore_not_owner), limit(timeout)));
    }

    // The hub waits up to `timeout` (default 5 s) for fresh data from the owners.
    Content get(const std::string &datastore, const std::string &path,
                std::optional<std::chrono::milliseconds> timeout = std::nullopt) {
        ydbx_content *out = nullptr;
        if (timeout)
            detail::check(ydbx_get_within(peer_.get(), detail::c(datastore), detail::c(path),
                                          static_cast<std::uint64_t>(timeout->count()), &out));
        else
            detail::check(ydbx_get(peer_.get(), detail::c(datastore), detail::c(path), &out));
        detail::Owned<ydbx_content, ydbx_content_free> found(out);
        return detail::content(*found);
    }

    std::vector<Datastore> datastores() {
        ydbx_datastores *out = nullptr;
        detail::check(ydbx_get_datastores(peer_.get(), &out));
        detail::Owned<ydbx_datastores, ydbx_datastores_free> found(out);
        std::vector<Datastore> list;
        for (std::size_t i = 0; i < found->count; i++) {
            const ydbx_datastore &d = found->items[i];
            list.push_back({d.name, detail::optional(d.schema), d.content,
                            detail::optional(d.config_from), d.message_defaults,
                            detail::optional(d.commit_to)});
        }
        return list;
    }

    std::vector<PeerSummary> list_peers(const std::optional<std::string> &name = std::nullopt) {
        ydbx_peers *out = nullptr;
        detail::check(ydbx_list_peers(peer_.get(), detail::c(name), &out));
        detail::Owned<ydbx_peers, ydbx_peers_free> found(out);
        return detail::peers(*found);
    }

    void event(const std::string &datastore, const std::string &path, const std::string &yaml) {
        detail::check(ydbx_event_send(peer_.get(), detail::c(datastore), detail::c(path),
                                      detail::c(yaml)));
    }
    // The data that the peer keeps at `path`. No message goes to the hub. It throws
    // Invalid if no local registration has the path.
    Content read(const std::string &datastore, const std::string &path) {
        ydbx_content *out = nullptr;
        detail::check(ydbx_read(peer_.get(), detail::c(datastore), detail::c(path), &out));
        detail::Owned<ydbx_content, ydbx_content_free> found(out);
        return detail::content(*found);
    }
    // Ask the owner of `path`. The reply is YAML text, or none.
    std::optional<std::string> call(
        const std::string &datastore, const std::string &path,
        const std::optional<std::string> &yaml = std::nullopt,
        std::chrono::milliseconds timeout = std::chrono::milliseconds(5000)) {
        char *out = nullptr;
        detail::check(ydbx_call(peer_.get(), detail::c(datastore), detail::c(path),
                                detail::c(yaml), static_cast<std::uint64_t>(timeout.count()),
                                &out));
        detail::Owned<char, ydbx_string_free> reply(out);
        return detail::optional(reply.get());
    }
    // The data of the paths of the registration before and after the change of `event`,
    // which is of Kind::Check or Kind::Apply: each is one tree from the root with all the
    // nodes of the paths, also those that stay. The peer makes them from the data that the
    // registration keeps. It throws Invalid if the registration keeps no data
    // (`local` false), or if the event has its answer.
    Trees trees(const Event &event) {
        ydbx_trees *out = nullptr;
        detail::check(ydbx_change_trees(peer_.get(), caller(event), event.id, &out));
        detail::Owned<ydbx_trees, ydbx_trees_free> found(out);
        return {detail::optional(found->old_yaml), detail::optional(found->new_yaml)};
    }
    void respond(const Event &call, const std::optional<std::string> &yaml = std::nullopt) {
        detail::check(ydbx_respond(peer_.get(), caller(call), call.id, detail::c(yaml)));
        state_->answered(call.from, call.id);
    }
    void respond_error(const Event &call, const std::string &code, const std::string &message) {
        detail::check(ydbx_respond_error(peer_.get(), caller(call), call.id,
                                         detail::c(code), detail::c(message)));
        state_->answered(call.from, call.id);
    }

    // Send a request and return its id at once. The reply is an event of Kind::Reply
    // from poll(). The id of a Register request is the number of the registration.
    std::uint64_t start(const Request &request) { return start(request, Callback()); }
    // start(), and serve() calls `callback` for the events of the request: the reply, the
    // events of a registration, and the calls and gets of an owner at its path or
    // below (the owner with the longest path gets them). An empty `callback` is
    // none: the Callback of the peer gets the events. The Peer keeps `callback` while the
    // request can get events.
    std::uint64_t start(const Request &request, Callback callback) {
        const std::vector<ydbx_change> list = detail::changes(request.changes);
        ydbx_request r;
        ydbx_request_init(&r, static_cast<int>(request.kind));
        r.datastore = detail::c(request.datastore);
        r.path = detail::c(request.path);
        r.yaml = detail::c(request.yaml);
        r.name = detail::c(request.name);
        r.if_version = detail::c(request.if_version);
        const ydbx_registration registration = request.registration.c();
        if (request.kind == RequestKind::Register)
            r.registration = &registration;
        r.changes = list.data();
        r.change_count = list.size();
        r.flags = flags(request.ignore_not_owner);
        r.reg = request.reg;
        if (request.timeout)
            r.timeout_ms = static_cast<std::uint64_t>(request.timeout->count());
        std::shared_ptr<detail::Slot> slot;
        if (callback)
            slot = state_->slot(std::move(callback));
        else if (request.kind == RequestKind::Unregister)
            slot = state_->slot({}); // the Peer sees the reply, so it can drop the old route
        if (slot) {
            r.callback = detail::serve_event;
            r.arg = slot.get();
        }
        std::uint64_t id = 0;
        detail::check(ydbx_start(open(), &r, &id));
        state_->start(id, request, std::move(slot));
        return id;
    }
    // Drop a call that waits for its reply, and tell the hub.
    void cancel(std::uint64_t id) { detail::check(ydbx_cancel(peer_.get(), id)); }

    // What arrived that no call was waiting for. Waits up to `timeout`.
    std::vector<Event> poll(std::chrono::milliseconds timeout = std::chrono::milliseconds(0)) {
        ydbx_events *out = nullptr;
        detail::check(
            ydbx_poll(peer_.get(), static_cast<std::uint32_t>(timeout.count()), &out));
        detail::Owned<ydbx_events, ydbx_events_free> found(out);
        std::vector<Event> list;
        for (std::size_t i = 0; i < found->count; i++) {
            list.push_back(detail::event(found->items[i]));
            state_->route(list.back(), nullptr);
        }
        return list;
    }

    // The Callback of the events that no request gets. An empty one is none: serve() drops
    // those events, and answers a call, a get, a check or an apply with the error
    // no_handler.
    void set_callback(Callback callback) {
        ydbx_peer *peer = open();
        std::shared_ptr<detail::Slot> slot;
        if (callback) {
            slot = state_->slot(std::move(callback), true);
            detail::check(ydbx_set_callback(peer, detail::serve_event, slot.get()));
        } else {
            detail::check(ydbx_set_callback(peer, nullptr, nullptr));
        }
        state_->drop(std::exchange(state_->peer, std::move(slot)));
    }

    // Call the Callbacks for at most `max` events that arrived (0: all). It does not wait.
    // It returns the number of events. Call it when fd() is readable.
    std::size_t serve(std::size_t max = 0) {
        ydbx_peer *peer = open();
        detail::Callbacks *s = state_.get();
        std::size_t served = 0;
        if (s->serving) { // in a Callback: InCallback
            detail::check(ydbx_serve(peer, max, &served));
            return served;
        }
        s->serving = true;
        const ydbx_status status = ydbx_serve(peer, max, &served);
        // a Callback can destroy this Peer: use only `s` from here
        s->serving = false;
        s->dropped.clear();
        std::exception_ptr error = std::exchange(s->error, nullptr);
        if (s->closed)
            delete s;
        if (error)
            std::rethrow_exception(error);
        detail::check(status);
        return served;
    }

private:
    static const char *caller(const Event &call) {
        if (call.kind != Kind::Call && call.kind != Kind::Get &&
            call.kind != Kind::Check && call.kind != Kind::Apply)
            throw Invalid(YDBX_INVALID,
                          "the event is not a call, a get, a check or an apply");
        return detail::c(call.from);
    }
    // The time that the owners have for a change. 0 is the time of the hub.
    static std::uint64_t limit(const std::optional<std::chrono::milliseconds> &timeout) {
        if (timeout && timeout->count() <= 0)
            throw Invalid(YDBX_INVALID, "`timeout` must be more than 0");
        return timeout ? static_cast<std::uint64_t>(timeout->count()) : 0;
    }
    static unsigned flags(bool ignore_not_owner) {
        return ignore_not_owner ? YDBX_IGNORE_NOT_OWNER : 0u;
    }
    ydbx_peer *open() const {
        if (!peer_)
            throw Invalid(YDBX_INVALID, "the peer was moved from");
        return peer_.get();
    }
    // Close the peer, then free the Callbacks. In serve(), serve() frees them.
    void release() noexcept {
        if (state_ && state_->serving) {
            state_->closed = true;
            (void)state_.release();
        }
        peer_.reset();
        state_.reset();
    }

    // state_ is first, so the peer closes before its Callbacks go
    std::unique_ptr<detail::Callbacks> state_;
    detail::Owned<ydbx_peer, ydbx_close> peer_;
};

} // namespace ydbx
#endif // YDBX_HPP
