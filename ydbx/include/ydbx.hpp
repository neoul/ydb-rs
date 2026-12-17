// libydbx for C++17: classes on the C functions of ydbx.h (docs/ffi-design.md).
//
// A failure is an exception. Objects free what they hold. One thread uses a Peer at a
// time. A Peer that was moved from refuses each call with Invalid.
#ifndef YDBX_HPP
#define YDBX_HPP

#include <chrono>
#include <cstdint>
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
enum class Op { Merge, Replace, Create, Delete, Remove };
enum class Kind {
    Change, Event, Stale, Synced, Call, Cancelled, Error, Reply, Lost, Connected, Owner,
    Refresh // a get wants fresh data: write it, then respond() (docs/pull-read-design.md)
};
enum class RequestKind {
    Claim, Unclaim, Lock, Unlock, Commit, Discard, Validate, Edit, Event, Subscribe,
    Unsubscribe, Get, Call, Peers
};

struct Options {
    bool provider = true;
    bool consumer = true;
    std::chrono::milliseconds lease{0}; // 0: the hub decides
    std::chrono::milliseconds connect_timeout{5000};
    std::size_t max_frame = 0; // 0: 16 MiB
    // The peer connects again after the connection is lost. It claims and subscribes
    // again, and writes the data of its claims again from its local data. poll() gives
    // the events Kind::Lost and Kind::Connected.
    bool reconnect = false;
    // The most bytes that wait to go to the hub (0: 128 MiB). A request that does not fit
    // throws QueueFull.
    std::size_t send_queue = 0;
};

struct Change {
    Op op;
    std::string path;
    std::optional<std::string> yaml; // none for Delete and Remove
};

struct Content {
    std::optional<std::string> yaml; // none: nothing at the path
    std::vector<std::string> stale;
    std::string version;
    // The paths whose owner gave no fresh data for this get (docs/pull-read-design.md).
    std::vector<std::string> unrefreshed;
};

struct Datastore {
    std::string name, write_permission;
    std::optional<std::string> schema;
    std::string content;
    std::optional<std::string> config_from;
    std::string message_defaults;
    std::optional<std::string> commit_to;
};

struct PeerSummary {
    std::string id, name;
    std::vector<std::string> roles;
    std::string transport;
    std::map<std::string, std::string> info;
};

// The options of subscribe(). The default has the content of now first, and keeps no data
// in the peer.
struct SubOptions {
    bool initial = true; // the content of now comes first, then Synced
    bool local = false;  // the peer keeps what the pattern matches, for read()
    // Only what changes from now on.
    static SubOptions without_initial() { return {false, false}; }
    // The peer keeps the data. The content of now always comes first then.
    static SubOptions with_local() { return {true, true}; }
    unsigned flags() const {
        return (initial ? 0u : YDBX_NO_INITIAL) | (local ? YDBX_LOCAL : 0u);
    }
};

// A request that does not block. ydbx.h says which members each kind uses.
struct Request {
    RequestKind kind;
    std::string datastore{}, path{}; // path: the pattern of Subscribe
    std::optional<std::string> yaml{}, name{}, if_version{};
    std::int64_t priority = 0;
    OnLost on_lost = OnLost::Stale;
    std::vector<Change> changes{};
    bool ignore_not_owner = false;
    bool initial = true;
    bool local = false; // Subscribe: keep the data in the peer, for read()
    std::uint64_t sub = 0;
    std::chrono::milliseconds timeout{5000};
    // Claim: a get asks this peer for fresh data, at most once in this time.
    std::optional<std::chrono::milliseconds> refresh{};
};

// The reply to a Request.
struct Reply {
    std::optional<Error> error;     // none: the request did what it says
    std::optional<Content> content; // of Get
    std::optional<std::string> yaml; // of Call
    std::vector<PeerSummary> peers; // of Peers
    bool ok() const { return !error; }
};

// What arrived. `kind` says which members are set (ydbx_event_kind of ydbx.h).
struct Event {
    Kind kind = Kind::Synced;
    std::uint64_t sub = 0;
    std::uint64_t id = 0;
    std::chrono::milliseconds timeout{0};
    std::string from, datastore, path;
    std::optional<std::string> yaml;
    std::string code, message;
    std::optional<ydbx::Reply> reply; // of Kind::Reply
    bool owner = false;               // of Kind::Owner: the peer owns `path` in `datastore`
    // of Kind::Change: `yaml` is a part of a change that is too large for one message, and
    // the next part comes after it. The change is complete with the first event that has
    // false here.
    bool more = false;
};

namespace detail {

inline Content content(const ydbx_content &c) {
    return {optional(c.yaml), {c.stale, c.stale + c.stale_count}, text(c.version),
            {c.unrefreshed, c.unrefreshed + c.unrefreshed_count}};
}

inline std::vector<PeerSummary> peers(const ydbx_peers &found) {
    std::vector<PeerSummary> list;
    for (std::size_t i = 0; i < found.count; i++) {
        const ydbx_peer_summary &p = found.items[i];
        PeerSummary s{p.id, p.name, {p.roles, p.roles + p.role_count}, p.transport, {}};
        for (std::size_t k = 0; k < p.info_count; k++)
            s.info.emplace(p.info[k].name, p.info[k].value);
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
    Peer(const std::string &addr, const std::string &name, const Options &options = {}) {
        ydbx_options o;
        ydbx_options_init(&o, detail::c(name));
        o.provider = options.provider;
        o.consumer = options.consumer;
        o.lease_ms = static_cast<std::uint64_t>(options.lease.count());
        o.connect_timeout_ms = static_cast<std::uint32_t>(options.connect_timeout.count());
        o.max_frame = options.max_frame;
        o.reconnect = options.reconnect;
        o.send_queue = options.send_queue;
        ydbx_peer *peer = nullptr;
        detail::check(ydbx_connect(detail::c(addr), &o, &peer));
        peer_.reset(peer);
    }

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

    // With `preempt` false, the claim that the peer makes again after a loss does not take
    // the path from an owner that is alive. An event of Kind::Owner tells the state. A hub
    // that started a short time ago follows the priority (see YDBX_NO_PREEMPT).
    void claim(const std::string &datastore, const std::string &path, std::int64_t priority = 0,
               OnLost on_lost = OnLost::Stale, bool preempt = true) {
        detail::check(ydbx_claim(peer_.get(), detail::c(datastore), detail::c(path), priority,
                                 static_cast<int>(on_lost), preempt ? 0u : YDBX_NO_PREEMPT));
    }
    // claim(), and a get of the data asks this peer for fresh data first, at most once in
    // `every`. An event of Kind::Refresh asks: write the data, then respond().
    void claim_refresh(const std::string &datastore, const std::string &path,
                       std::chrono::milliseconds every, std::int64_t priority = 0,
                       OnLost on_lost = OnLost::Stale, bool preempt = true) {
        if (every.count() < 0)
            throw Invalid(YDBX_INVALID, "`every` must be 0 or more");
        detail::check(ydbx_claim_refresh(peer_.get(), detail::c(datastore), detail::c(path),
                                         priority, static_cast<int>(on_lost),
                                         preempt ? 0u : YDBX_NO_PREEMPT,
                                         static_cast<std::uint64_t>(every.count())));
    }
    void unclaim(const std::string &datastore, const std::string &path) {
        detail::check(ydbx_unclaim(peer_.get(), detail::c(datastore), detail::c(path)));
    }
    void lock(const std::string &datastore) {
        detail::check(ydbx_lock(peer_.get(), detail::c(datastore)));
    }
    void unlock(const std::string &datastore) {
        detail::check(ydbx_unlock(peer_.get(), detail::c(datastore)));
    }
    void commit(const std::string &candidate) {
        detail::check(ydbx_commit(peer_.get(), detail::c(candidate)));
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
    // All changes apply, or none. With `if_version`, only at that version.
    void edit(const std::string &datastore, const std::vector<Change> &changes,
              const std::optional<std::string> &if_version = std::nullopt,
              bool ignore_not_owner = false) {
        const std::vector<ydbx_change> list = detail::changes(changes);
        detail::check(ydbx_edit(peer_.get(), detail::c(datastore), list.data(), list.size(),
                                detail::c(if_version), flags(ignore_not_owner)));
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
            list.push_back({d.name, d.write_permission, detail::optional(d.schema), d.content,
                            detail::optional(d.config_from), d.message_defaults,
                            detail::optional(d.commit_to)});
        }
        return list;
    }

    std::vector<PeerSummary> peers(const std::optional<std::string> &name = std::nullopt) {
        ydbx_peers *out = nullptr;
        detail::check(ydbx_list_peers(peer_.get(), detail::c(name), &out));
        detail::Owned<ydbx_peers, ydbx_peers_free> found(out);
        return detail::peers(*found);
    }

    void event(const std::string &datastore, const std::string &path, const std::string &yaml) {
        detail::check(ydbx_event_send(peer_.get(), detail::c(datastore), detail::c(path),
                                      detail::c(yaml)));
    }
    std::uint64_t subscribe(const std::string &datastore, const std::string &pattern,
                            SubOptions options = {}) {
        std::uint64_t sub = 0;
        const unsigned flags = options.flags();
        detail::check(ydbx_subscribe(peer_.get(), detail::c(datastore), detail::c(pattern),
                                     flags, &sub));
        return sub;
    }
    // The data that the peer keeps at `path`. No message goes to the hub. It throws
    // Invalid if no local subscription has the path.
    Content read(const std::string &datastore, const std::string &path) {
        ydbx_content *out = nullptr;
        detail::check(ydbx_read(peer_.get(), detail::c(datastore), detail::c(path), &out));
        detail::Owned<ydbx_content, ydbx_content_free> found(out);
        return detail::content(*found);
    }
    void unsubscribe(std::uint64_t sub) { detail::check(ydbx_unsubscribe(peer_.get(), sub)); }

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
    void respond(const Event &call, const std::optional<std::string> &yaml = std::nullopt) {
        detail::check(ydbx_respond(peer_.get(), caller(call), call.id, detail::c(yaml)));
    }
    void respond_error(const Event &call, const std::string &code, const std::string &message) {
        detail::check(ydbx_respond_error(peer_.get(), caller(call), call.id,
                                         detail::c(code), detail::c(message)));
    }

    // Send a request and return its id at once. The reply is an event of Kind::Reply
    // from poll(). The id of a Subscribe request is the number of the subscription.
    std::uint64_t start(const Request &request) {
        const std::vector<ydbx_change> list = detail::changes(request.changes);
        ydbx_request r;
        ydbx_request_init(&r, static_cast<int>(request.kind));
        r.datastore = detail::c(request.datastore);
        r.path = detail::c(request.path);
        r.yaml = detail::c(request.yaml);
        r.name = detail::c(request.name);
        r.if_version = detail::c(request.if_version);
        r.priority = request.priority;
        r.on_lost = static_cast<int>(request.on_lost);
        r.changes = list.data();
        r.change_count = list.size();
        r.flags = flags(request.ignore_not_owner) | SubOptions{request.initial, request.local}.flags();
        r.sub = request.sub;
        r.timeout_ms = static_cast<std::uint64_t>(request.timeout.count());
        if (request.refresh) {
            if (request.refresh->count() <= 0)
                throw Invalid(YDBX_INVALID, "`refresh` must be 1 ms or more, or none");
            r.refresh_ms = static_cast<std::uint64_t>(request.refresh->count());
        }
        std::uint64_t id = 0;
        detail::check(ydbx_start(peer_.get(), &r, &id));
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
            const ydbx_event &e = found->items[i];
            list.push_back({static_cast<Kind>(e.kind), e.sub, e.id,
                            std::chrono::milliseconds(e.timeout_ms), detail::text(e.from),
                            detail::text(e.datastore), detail::text(e.path),
                            detail::optional(e.yaml), detail::text(e.code),
                            detail::text(e.message), std::nullopt, e.owner != 0,
                            e.more != 0});
            if (e.reply)
                list.back().reply = detail::reply(*e.reply);
        }
        return list;
    }

private:
    static const char *caller(const Event &call) {
        if (call.kind != Kind::Call && call.kind != Kind::Refresh)
            throw Invalid(YDBX_INVALID, "the event is not a call or a refresh");
        return detail::c(call.from);
    }
    static unsigned flags(bool ignore_not_owner) {
        return ignore_not_owner ? YDBX_IGNORE_NOT_OWNER : 0u;
    }
    ydbx_peer *open() const {
        if (!peer_)
            throw Invalid(YDBX_INVALID, "the peer was moved from");
        return peer_.get();
    }

    detail::Owned<ydbx_peer, ydbx_close> peer_;
};

} // namespace ydbx
#endif // YDBX_HPP
