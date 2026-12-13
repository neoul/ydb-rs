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
enum class Kind { Change, Event, Stale, Synced, Call, Cancelled, Error };

struct Options {
    bool provider = true;
    bool consumer = true;
    std::chrono::milliseconds lease{0}; // 0: the hub decides
    std::chrono::milliseconds connect_timeout{5000};
    std::size_t max_frame = 0; // 0: 16 MiB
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
        ydbx_peer *peer = nullptr;
        detail::check(ydbx_connect(detail::c(addr), &o, &peer));
        peer_.reset(peer);
    }

    // The fd for an event loop. When it is readable, call poll().
    int fd() const { return ydbx_fd(open()); }
    std::string id() const { return ydbx_id(open()); }
    std::string hub_id() const { return ydbx_hub_id(open()); }
    std::chrono::milliseconds lease() const {
        return std::chrono::milliseconds(ydbx_lease_ms(open()));
    }

    void claim(const std::string &datastore, const std::string &path, std::int64_t priority = 0,
               OnLost on_lost = OnLost::Stale) {
        detail::check(ydbx_claim(peer_.get(), detail::c(datastore), detail::c(path), priority,
                                 static_cast<int>(on_lost)));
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
        std::vector<ydbx_change> list;
        list.reserve(changes.size());
        for (const Change &change : changes)
            list.push_back({static_cast<int>(change.op), detail::c(change.path),
                            detail::c(change.yaml)});
        detail::check(ydbx_edit(peer_.get(), detail::c(datastore), list.data(), list.size(),
                                detail::c(if_version), flags(ignore_not_owner)));
    }

    Content get(const std::string &datastore, const std::string &path) {
        ydbx_content *out = nullptr;
        detail::check(ydbx_get(peer_.get(), detail::c(datastore), detail::c(path), &out));
        detail::Owned<ydbx_content, ydbx_content_free> found(out);
        return {detail::optional(found->yaml),
                {found->stale, found->stale + found->stale_count},
                detail::text(found->version)};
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
        std::vector<PeerSummary> list;
        for (std::size_t i = 0; i < found->count; i++) {
            const ydbx_peer_summary &p = found->items[i];
            PeerSummary s{p.id, p.name, {p.roles, p.roles + p.role_count}, p.transport, {}};
            for (std::size_t k = 0; k < p.info_count; k++)
                s.info.emplace(p.info[k].name, p.info[k].value);
            list.push_back(std::move(s));
        }
        return list;
    }

    void event(const std::string &datastore, const std::string &path, const std::string &yaml) {
        detail::check(ydbx_event_send(peer_.get(), detail::c(datastore), detail::c(path),
                                      detail::c(yaml)));
    }
    std::uint64_t subscribe(const std::string &datastore, const std::string &pattern,
                            bool initial = true) {
        std::uint64_t sub = 0;
        detail::check(ydbx_subscribe(peer_.get(), detail::c(datastore), detail::c(pattern),
                                     initial, &sub));
        return sub;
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
                            detail::text(e.message)});
        }
        return list;
    }

private:
    static const char *caller(const Event &call) {
        if (call.kind != Kind::Call)
            throw Invalid(YDBX_INVALID, "the event is not a call");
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
