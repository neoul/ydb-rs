// ydb.hpp — C++17 interface of YAML DataBlock (header-only, wraps ydb.h).
//
//   ydb::DataBlock db("system");
//   db.write("system:\n  hostname: box\n");
//   db.set(".system.fan[0].speed", "100");
//   std::optional<std::string> v = db.get("/system/fan/0/speed");
//   db.on_write(".system", [](const ydb::Change& c) { ... });
//
// Errors throw ydb::Error (std::runtime_error) carrying the ydb_res code.
#ifndef YDB_HPP
#define YDB_HPP

#include "ydb.h"

#include <chrono>
#include <cstdint>
#include <functional>
#include <map>
#include <memory>
#include <optional>
#include <stdexcept>
#include <string>
#include <string_view>
#include <utility>

namespace ydb {

class Error : public std::runtime_error {
public:
    Error(ydb_res code, const std::string& msg) : std::runtime_error(msg), code_(code) {}
    ydb_res code() const noexcept { return code_; }

private:
    ydb_res code_;
};

enum class Op : char { Create = 'c', Replace = 'r', Delete = 'd' };

struct Change {
    Op op;
    std::string path;                     // yq form, e.g. ".system.fan[0].speed"
    std::optional<std::string> old_value; // absent for containers / creates
    std::optional<std::string> new_value; // absent for containers / deletes
};

struct WalkFlags {
    static constexpr int LeafOnly = YDB_WALK_LEAF_ONLY;
    static constexpr int ValueOnly = YDB_WALK_VALUE_ONLY;
    static constexpr int LeafFirst = YDB_WALK_LEAF_FIRST;
};

namespace detail {
inline void check(ydb_res r) {
    if (r != YDB_OK) throw Error(r, ydb_last_error());
}
struct Free {
    void operator()(char* p) const noexcept { ydb_free(p); }
};
using Owned = std::unique_ptr<char, Free>;
inline std::optional<std::string> take(char* p) {
    if (!p) return std::nullopt;
    Owned o(p);
    return std::string(o.get());
}
inline std::optional<std::string> opt(const char* p) {
    return p ? std::optional<std::string>(p) : std::nullopt;
}
} // namespace detail

/// A YAML DataBlock instance. Movable, not copyable.
class DataBlock {
public:
    using WriteHook = std::function<void(const Change&)>;
    /// Return YAML (relative to the hook path) to merge, or std::nullopt.
    using ReadHook = std::function<std::optional<std::string>(const std::string& path)>;
    /// Return false to stop. `value` is std::nullopt for containers.
    using WalkFn = std::function<bool(const std::string& path, const std::optional<std::string>& value)>;

    explicit DataBlock(const std::string& name) : db_(ydb_open(name.c_str())) {
        if (!db_) throw Error(YDB_E_INVALID_ARGS, "ydb_open failed");
    }
    DataBlock(DataBlock&&) noexcept = default;
    DataBlock& operator=(DataBlock&&) noexcept = default;
    DataBlock(const DataBlock&) = delete;
    DataBlock& operator=(const DataBlock&) = delete;
    ~DataBlock() = default;

    ydb_t* handle() const noexcept { return db_.get(); }
    std::string id() const { return ydb_id(db_.get()); }
    void set_id(const std::string& id) { detail::check(ydb_set_id(db_.get(), id.c_str())); }

    // -- writing
    void write(const std::string& yaml) { detail::check(ydb_write(db_.get(), yaml.c_str())); }
    void remove_yaml(const std::string& yaml) { detail::check(ydb_delete(db_.get(), yaml.c_str())); }
    void load(const std::string& file) { detail::check(ydb_load(db_.get(), file.c_str())); }
    size_t write_path(const std::string& assignment) {
        size_t n = 0;
        detail::check(ydb_path_write(db_.get(), assignment.c_str(), &n));
        return n;
    }
    size_t set(const std::string& path, const std::string& value) {
        size_t n = 0;
        detail::check(ydb_set(db_.get(), path.c_str(), value.c_str(), &n));
        return n;
    }
    void write_at(const std::string& path, const std::string& yaml) {
        detail::check(ydb_write_at(db_.get(), path.c_str(), yaml.c_str()));
    }
    void write_json(const std::string& path, const std::string& json) {
        detail::check(ydb_write_json(db_.get(), path.c_str(), json.c_str()));
    }
    /// YANG: declare a keyed list ("name" or "prefix next-hop") or a leaf-list.
    void define_list(const std::string& path, const std::string& keys, bool user_ordered = false) {
        detail::check(ydb_define_list(db_.get(), path.c_str(), keys.c_str(), user_ordered ? 1 : 0));
    }
    void define_leaf_list(const std::string& path, bool user_ordered = false) {
        detail::check(ydb_define_leaf_list(db_.get(), path.c_str(), user_ordered ? 1 : 0));
    }
    /// YANG modules: load one (imports are found next to it or on the search path).
    void load_yang(const std::string& file) { detail::check(ydb_load_yang(db_.get(), file.c_str())); }
    void add_yang_path(const std::string& dir) { detail::check(ydb_add_yang_path(db_.get(), dir.c_str())); }
    void set_strict(bool strict) { detail::check(ydb_set_strict(db_.get(), strict ? 1 : 0)); }
    void set_lenient_schema(bool lenient) {
        detail::check(ydb_set_lenient_schema(db_.get(), lenient ? 1 : 0));
    }
    /// JSON array of {"path", "message"}; "[]" when the tree is valid.
    std::string validate() const { return detail::take(ydb_validate(db_.get())).value_or("[]"); }
    std::optional<std::string> schema_tree() const { return detail::take(ydb_schema_tree(db_.get())); }
    size_t remove(const std::string& path) {
        size_t n = 0;
        detail::check(ydb_remove(db_.get(), path.c_str(), &n));
        return n;
    }
    void clear() { detail::check(ydb_clear(db_.get())); }

    // -- reading
    std::optional<std::string> get(const std::string& path) const {
        return detail::take(ydb_get(db_.get(), path.c_str()));
    }
    std::string get_or(const std::string& path, std::string fallback) const {
        auto v = get(path);
        return v ? *v : std::move(fallback);
    }
    bool exists(const std::string& path) const { return ydb_exists(db_.get(), path.c_str()) != 0; }
    std::optional<std::string> dump(const std::string& path = "/") const {
        return detail::take(ydb_dump(db_.get(), path.c_str()));
    }
    std::optional<std::string> json(const std::string& path = "/") const {
        return detail::take(ydb_get_json(db_.get(), path.c_str()));
    }
    /// JSON array of {"path", "value"} objects.
    std::string query(const std::string& expr) const {
        auto r = detail::take(ydb_query(db_.get(), expr.c_str()));
        if (!r) throw Error(YDB_E_PATH, ydb_last_error());
        return *r;
    }
    void walk(const std::string& path, int flags, const WalkFn& fn) const {
        struct Ctx { const WalkFn* fn; } ctx{&fn};
        detail::check(ydb_walk(db_.get(), path.c_str(), flags,
            [](void* u, const char* p, const char* v) -> int {
                auto* c = static_cast<Ctx*>(u);
                return (*c->fn)(p, detail::opt(v)) ? 0 : 1;
            }, &ctx));
    }

    // -- hooks (callbacks must not call back into this DataBlock)
    std::uint64_t on_write(const std::string& path, WriteHook hook) {
        auto holder = std::make_unique<WriteHook>(std::move(hook));
        std::uint64_t id = ydb_on_write(db_.get(), path.c_str(),
            [](void* u, char op, const char* p, const char* o, const char* n) {
                (*static_cast<WriteHook*>(u))(Change{static_cast<Op>(op), p, detail::opt(o), detail::opt(n)});
            }, holder.get());
        if (!id) detail::check(YDB_E_INVALID_ARGS);
        write_hooks_.emplace(id, std::move(holder));
        return id;
    }
    std::uint64_t on_read(const std::string& path, ReadHook hook) {
        auto holder = std::make_unique<ReadHook>(std::move(hook));
        std::uint64_t id = ydb_on_read(db_.get(), path.c_str(),
            [](void* u, const char* p, ydb_buf* out) {
                if (auto y = (*static_cast<ReadHook*>(u))(p)) ydb_buf_write(out, y->c_str());
            }, holder.get());
        if (!id) detail::check(YDB_E_INVALID_ARGS);
        read_hooks_.emplace(id, std::move(holder));
        return id;
    }
    void remove_hook(std::uint64_t id) {
        detail::check(ydb_remove_hook(db_.get(), id));
        write_hooks_.erase(id);
        read_hooks_.erase(id);
    }

    // -- IPC
    void connect(const std::string& addr, const std::string& flags) {
        detail::check(ydb_connect(db_.get(), addr.c_str(), flags.c_str()));
    }
    void disconnect(const std::string& addr) { detail::check(ydb_disconnect(db_.get(), addr.c_str())); }
    bool is_connected() const { return ydb_is_connected(db_.get()) != 0; }
    void serve(std::chrono::milliseconds timeout) {
        detail::check(ydb_serve(db_.get(), static_cast<int>(timeout.count())));
    }
    void serve_forever() { detail::check(ydb_serve(db_.get(), -1)); }
    int fd() const { return ydb_fd(db_.get()); }
    void flush() { detail::check(ydb_flush(db_.get())); }
    void sync(const std::string& path = "/") { detail::check(ydb_sync(db_.get(), path.c_str())); }
    void set_timeout(std::chrono::milliseconds t) {
        detail::check(ydb_set_timeout(db_.get(), static_cast<int>(t.count())));
    }
    void whisper_write(const std::string& assignment) {
        detail::check(ydb_whisper_write(db_.get(), assignment.c_str()));
    }
    void whisper_delete(const std::string& path) { detail::check(ydb_whisper_delete(db_.get(), path.c_str())); }

private:
    struct Close {
        void operator()(ydb_t* d) const noexcept { ydb_close(d); }
    };
    // Declared before db_ so that the handle (which references these
    // callbacks) is closed first on destruction.
    std::map<std::uint64_t, std::unique_ptr<WriteHook>> write_hooks_;
    std::map<std::uint64_t, std::unique_ptr<ReadHook>> read_hooks_;
    std::unique_ptr<ydb_t, Close> db_;
};

} // namespace ydb

#endif // YDB_HPP
