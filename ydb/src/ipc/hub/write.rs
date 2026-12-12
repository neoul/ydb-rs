//! Writing: the owner check and the change of the stored content.

use super::*;

impl Hub {
    /// The owner check of a write or an event.
    pub(super) fn may_write(
        &self,
        peer: &str,
        datastore: &str,
        path: &[String],
    ) -> Result<(), (Code, String)> {
        match self.claims.owner(datastore, path) {
            None => Err((Code::NotOwner, "no provider claims this path".into())),
            Some(o) if o.peer != peer => Err((
                Code::NotOwner,
                format!("`{}` is owned by another peer", path::to_string(path)),
            )),
            Some(_) if self.claims.foreign_below(peer, datastore, path) => Err((
                Code::NotOwner,
                "another peer owns data below this path".into(),
            )),
            Some(_) => Ok(()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn write(
        &mut self,
        out: &mut Vec<Out>,
        peer: &str,
        datastore: &str,
        path: &str,
        op: Op,
        payload: Option<Value>,
        ignore: bool,
        now: Instant,
    ) -> Result<(), (Code, String)> {
        self.known(datastore)?;
        let p = path::parse_path(path).map_err(|e| (Code::BadRequest, e))?;
        if op == Op::Merge && payload.is_none() {
            return Err((Code::BadRequest, "`payload` is missing".into()));
        }
        if let Err(e) = self.may_write(peer, datastore, &p) {
            return if ignore { Ok(()) } else { Err(e) };
        }
        let s = self.stores.get_mut(datastore).expect("known datastore");
        match (&op, &payload) {
            (Op::Merge, Some(v)) => s.put(&p, v),
            _ => s.delete(&p),
        }
        .map_err(|e| (Code::BadRequest, e))?;
        self.notify(out, datastore, &p, op, payload, now);
        Ok(())
    }
}
