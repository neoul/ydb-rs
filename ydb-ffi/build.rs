fn main() {
    // Give the shared library a versioned soname so it can be installed as
    // libydb.so.0 with a libydb.so symlink.
    println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libydb.so.0");
}
