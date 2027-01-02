//! Iteration: iterator records, `for-of`, `for await`, `for-in`.
//!
//! An iterator record is four consecutive registers: the iterator, its `next` method, whether it is done, and the index of the next
//! element if the iterator is just an array; otherwise that one is undefined. For `for await` it is only the first three. A loop over an
//! array literal goes through registers right before the record, which has their number instead of a `next` method.

use j8bytecode::{CatchPrediction, Constant, Op, Runtime};
use j8framework::Error;
use oxc_ast::ast::{BindingPattern, Expression, ForInStatement, ForOfStatement, ForStatementLeft};
use oxc_span::GetSpan;

use super::{COMPLETION_THROW, Compiler, Control, DebugInfo};
use crate::emit::{Label, Reg};
use crate::scope::{Decls, Using};

impl<'a> Compiler<'a, '_> {
    /// The iterator record of `value[Symbol.iterator]()`.
    pub(super) fn iterate(&mut self, value: Reg) -> Reg {
        let rec = self.temps(4);
        let mut plain = Label::default();
        self.op(Op::IteratorStart, rec, value, Reg(0));
        self.undefined(rec.offset(1));
        self.branch_if(Op::JumpIfNotUndefined, rec.offset(3), &mut plain);
        self.get_named(rec.offset(1), rec, "next");
        self.bind(&mut plain);
        self.boolean(rec.offset(2), false);
        rec
    }

    /// Evaluates `parts` into the registers after `base`, and gives the iterator record of an array of them. The array only gets made if something
    /// could show that there is none. Else the record has the number of its elements in place of the `next` method.
    fn iterate_parts(&mut self, base: Reg, parts: &[&'a Expression<'a>]) -> Result<Reg, Error> {
        let count = u16::try_from(parts.len()).expect("only a few");
        for (i, e) in (1..).zip(parts) {
            self.expr(e, base.offset(i))?;
        }
        // The elements are right before it, where the executor looks for them.
        let rec = self.temps(4);
        debug_assert_eq!(rec.0, base.0 + count + 1);
        let (mut plain, mut end) = (Label::default(), Label::default());
        self.undefined(rec);
        self.op(Op::IteratorStart, rec, rec, Reg(1));
        self.branch_if(Op::JumpIfNotUndefined, rec.offset(3), &mut plain);
        self.array_of_parts(base, parts.len());
        self.op(Op::IteratorStart, rec, base, Reg(0));
        self.get_named(rec.offset(1), rec, "next");
        self.jump(&mut end);
        self.bind(&mut plain);
        self.int(rec.offset(1), i32::from(count));
        self.bind(&mut end);
        self.boolean(rec.offset(2), false);
        Ok(rec)
    }

    /// `d = ` the next one of the `count` values after `base`, and goes to `got`, if `rec` goes through them without an array.
    fn next_part(&mut self, rec: Reg, base: Reg, count: u16, d: Reg, got: &mut Label) {
        let (index, mut other, mut taken) = (rec.offset(3), Label::default(), Label::default());
        self.branch_if(Op::JumpIfUndefined, index, &mut other);
        for i in 0..count {
            let mut next = Label::default();
            self.e().branch(Op::JumpIfNeImm, index.0, i, &mut next);
            self.mov(d, base.offset(i + 1));
            self.jump(&mut taken);
            self.bind(&mut next);
        }
        // `Self::iterator_next` finds that the record is done.
        self.boolean(rec.offset(2), true);
        self.jump(&mut other);
        self.bind(&mut taken);
        self.op_n(Op::AddImm, index, index, 1);
        self.jump(got);
        self.bind(&mut other);
    }

    /// `d = ` the next value of the record; goes to `finished` if there is none.
    fn step(&mut self, rec: Reg, d: Reg, finished: &mut Label) {
        let r = self.temp();
        let done = self.temp();
        let mut stepped = Label::default();
        self.op(Op::IteratorNext, d, rec, done);
        self.branch_if(Op::JumpIfNotUndefined, done, &mut stepped);
        self.call_with(r, rec.offset(1), Some(rec), &[]);
        let mut ok = Label::default();
        self.branch_if(Op::JumpIfReceiver, r, &mut ok);
        self.runtime_with(Runtime::ThrowIteratorResultNotAnObject, &[r], r);
        self.bind(&mut ok);
        self.get_named(done, r, "done");
        self.branch_if(Op::JumpIfTrue, done, finished);
        self.get_named(d, r, "value");
        self.boolean(done, false);
        self.bind(&mut stepped);
        self.branch_if(Op::JumpIfTrue, done, finished);
        self.release(r);
    }

    /// `d = ` the next value, `undefined` once the iterator is done.
    pub(super) fn iterator_next(&mut self, rec: Reg, d: Reg) {
        let done = rec.offset(2);
        let mut finished = Label::default();
        let mut end = Label::default();
        self.branch_if(Op::JumpIfTrue, done, &mut finished);
        self.boolean(done, true);
        self.step(rec, d, &mut finished);
        self.boolean(done, false);
        self.jump(&mut end);
        self.bind(&mut finished);
        self.undefined(d);
        self.bind(&mut end);
    }

    /// `d = ` an array of the remaining values.
    pub(super) fn iterator_rest(&mut self, rec: Reg, d: Reg) {
        let done = rec.offset(2);
        let arr = self.temp();
        let index = self.temp();
        let t = self.temp();
        self.e().wide(Op::NewArrayEmpty, arr, 0);
        self.int(index, 0);
        let mut end = Label::default();
        self.branch_if(Op::JumpIfTrue, done, &mut end);
        self.boolean(done, true);
        let header = self.e().loop_header();
        self.step(rec, t, &mut end);
        self.op(Op::SetInArrayLiteral, t, arr, index);
        self.op_n(Op::AddImm, index, index, 1);
        self.e().branch_back(Op::JumpLoop, 0, 0, header);
        self.bind(&mut end);
        self.mov(d, arr);
        self.release(arr);
    }

    /// `d = ` the iterator's `return` method; goes to `none` if there is none.
    fn return_method(&mut self, rec: Reg, d: Reg, none: &mut Label) {
        let mut object = Label::default();
        let mut got = Label::default();
        self.branch_if(Op::JumpIfUndefined, rec.offset(3), &mut object);
        self.op(Op::IteratorReturn, d, rec, Reg(0));
        self.jump(&mut got);
        self.bind(&mut object);
        self.get_named(d, rec, "return");
        self.bind(&mut got);
        self.branch_if(Op::JumpIfNullish, d, none);
    }

    /// IteratorClose for a normal completion: calls `return` and checks its result.
    pub(super) fn iterator_close(&mut self, rec: Reg) {
        let done = rec.offset(2);
        let mut end = Label::default();
        self.branch_if(Op::JumpIfTrue, done, &mut end);
        self.boolean(done, true);
        let m = self.temp();
        self.return_method(rec, m, &mut end);
        self.call_with(m, m, Some(rec), &[]);
        self.branch_if(Op::JumpIfReceiver, m, &mut end);
        self.runtime_with(Runtime::ThrowIteratorResultNotAnObject, &[m], m);
        self.bind(&mut end);
        self.release(m);
    }

    /// IteratorClose for a throw completion: calls `return` and ignores whatever it does.
    pub(super) fn iterator_close_quiet(&mut self, rec: Reg) {
        let mut end = Label::default();
        self.branch_if(Op::JumpIfTrue, rec.offset(2), &mut end);
        let _ = self.try_catch(
            CatchPrediction::Caught,
            |c| {
                let mut skip = Label::default();
                let m = c.temp();
                c.return_method(rec, m, &mut skip);
                c.call_with(m, m, Some(rec), &[]);
                c.bind(&mut skip);
                c.release(m);
                Ok(())
            },
            |_, _| Ok(()),
        );
        self.bind(&mut end);
    }

    /// Runs `f`, closing the iterator when it throws or leaves with a break, continue or return.
    pub(super) fn close_iterator_on_abrupt(&mut self, iter: Reg, f: impl FnOnce(&mut Self) -> Result<(), Error>) -> Result<(), Error> {
        self.closing_on_throw(iter, |c| {
            // A return injected at a suspended yield also exits the destructuring pattern.
            c.frame().controls.push(Control::Iterator(iter));
            f(c)?;
            c.frame().controls.pop();
            Ok(())
        })
    }

    fn closing_on_throw(&mut self, iter: Reg, f: impl FnOnce(&mut Self) -> Result<(), Error>) -> Result<(), Error> {
        self.try_catch(CatchPrediction::Uncaught, f, |c, ex| {
            c.iterator_close_quiet(iter);
            c.op(Op::ReThrow, Reg(0), ex, Reg(0));
            Ok(())
        })
    }

    fn for_left(&mut self, left: &'a ForStatementLeft<'a>, v: Reg) -> Result<(), Error> {
        match left {
            ForStatementLeft::VariableDeclaration(d) => {
                let decl = d.declarations.first().ok_or_else(|| self.unsupported(d.span, "an empty declaration"))?;
                self.dispose_later(d.kind, v);
                self.bind_pattern(&decl.id, v, true)
            }
            t => self.assign_target(t.as_assignment_target().ok_or_else(|| self.unsupported(t.span(), "for-in / for-of target"))?, v),
        }
    }

    /// The pattern that a loop's variables are, if it is one of an array with two names, or one.
    fn pair(left: &'a ForStatementLeft<'a>) -> Option<&'a BindingPattern<'a>> {
        let ForStatementLeft::VariableDeclaration(d) = left else { return None };
        let pattern = &d.declarations.first()?.id;
        let BindingPattern::ArrayPattern(a) = pattern else { return None };
        let names = a.elements.iter().all(|e| matches!(e, Some(BindingPattern::BindingIdentifier(_))));
        (names && a.rest.is_none() && matches!(a.elements.len(), 1 | 2)).then_some(pattern)
    }

    /// Binds a pattern that [`Self::pair`] gave to the values after the register `entry`.
    fn bind_entry(&mut self, pattern: &'a BindingPattern<'a>, entry: Reg) -> Result<(), Error> {
        if let Some(names) = self.plain_names(pattern) {
            (1..).zip(&names).for_each(|(i, name)| self.store(name, true, entry.offset(i)));
            return Ok(());
        }
        self.array_of_parts(entry, 2);
        self.bind_pattern(pattern, entry, true)
    }

    /// Evaluates what a loop goes over. The names its head declares are there, but have no value yet.
    fn for_right(&mut self, left: &'a ForStatementLeft<'a>, right: &'a Expression<'a>, d: Reg) -> Result<(), Error> {
        match Decls::for_right(self.src.text, left, right) {
            Some(names) => self.scoped(&names, |c| c.expr(right, d)),
            None => self.expr(right, d),
        }
    }

    pub(super) fn for_of(&mut self, f: &'a ForOfStatement<'a>) -> Result<(), Error> {
        if f.r#await {
            return self.for_await(f);
        }
        let labels = self.take_labels();
        // `for (const side of [-1, 1])` needs no array.
        let parts = Self::array_parts(&f.right).filter(|parts| !parts.is_empty() && Decls::for_right(self.src.text, &f.left, &f.right).is_none());
        let count = parts.as_ref().map_or(0, |parts| u16::try_from(parts.len()).expect("only a few"));
        let src = self.temps(count + 1);
        let iter = match parts {
            Some(parts) => self.iterate_parts(src, &parts)?,
            None => {
                self.for_right(&f.left, &f.right, src)?;
                self.at_name(f.right.span().start);
                self.iterate(src)
            }
        };
        self.frame().controls.push(Control::Iterator(iter));
        let v = self.temp();
        let header = self.e().loop_header();
        let mut exit = Label::default();
        self.branch_if(Op::JumpIfTrue, iter.offset(2), &mut exit);
        // `for (const [key, value] of map)` needs no array for each entry.
        let pair = Self::pair(&f.left).map(|pattern| (pattern, self.temps(3)));
        let mut got = Label::default();
        if let Some((_, entry)) = pair {
            let mut usual = Label::default();
            self.undefined(entry);
            self.branch_if(Op::JumpIfNotUndefined, iter.offset(3), &mut usual);
            self.mov(entry, iter);
            self.mov(entry.offset(1), iter.offset(1));
            self.runtime(Runtime::StepEntry, entry, 2);
            self.branch_if(Op::JumpIfUndefined, entry, &mut usual);
            self.branch_if(Op::JumpIfFalse, entry, &mut got);
            self.boolean(iter.offset(2), true);
            self.jump(&mut exit);
            self.bind(&mut usual);
        }
        if count > 0 {
            self.next_part(iter, src, count, v, &mut got);
        }
        let mut exhausted = (count == 0 && pair.is_none() && self.debug == DebugInfo::Omit).then(Label::default);
        if let Some(end) = &mut exhausted {
            // The head already checked done. A failed step leaves the record done, so that
            // an abrupt exit from next, done or value cannot close the iterator a second time.
            self.boolean(iter.offset(2), true);
            self.step(iter, v, end);
            self.boolean(iter.offset(2), false);
        } else {
            self.iterator_next(iter, v);
            self.branch_if(Op::JumpIfTrue, iter.offset(2), &mut exit);
        }
        self.bind(&mut got);
        self.push_jump(labels, true, true);
        self.closing_on_throw(iter, |c| {
            c.scoped(&Decls::for_head(&f.left), |c| {
                c.disposing(Using::in_head(&f.left), |c| {
                    let mut bound = Label::default();
                    if let Some((pattern, entry)) = pair {
                        let mut usual = Label::default();
                        c.branch_if(Op::JumpIfUndefined, entry, &mut usual);
                        c.bind_entry(pattern, entry)?;
                        c.jump(&mut bound);
                        c.bind(&mut usual);
                    }
                    c.for_left(&f.left, v)?;
                    c.bind(&mut bound);
                    c.statement(&f.body)
                })
            })
        })?;
        self.loop_back(header);
        self.pop_jump();
        self.iterator_close(iter);
        if let Some(mut end) = exhausted {
            self.jump(&mut exit);
            self.bind(&mut end);
            // A custom iterator can finish without overwriting the previous value.
            self.undefined(v);
        }
        self.bind(&mut exit);
        self.frame().controls.pop();
        self.release(src);
        Ok(())
    }

    fn for_await(&mut self, f: &'a ForOfStatement<'a>) -> Result<(), Error> {
        let labels = self.take_labels();
        let src = self.temp();
        self.for_right(&f.left, &f.right, src)?;
        let rec = self.async_iterate(src);
        let done = rec.offset(2);
        let next_result = self.temp();
        self.boolean(done, false);
        let prediction = CatchPrediction::AsyncAwait;
        self.try_finally(
            prediction,
            |c| {
                let header = c.e().loop_header();
                let mut exit = Label::default();
                c.boolean(done, true);
                c.call_with(next_result, rec.offset(1), Some(rec), &[]);
                c.await_value(next_result, next_result);
                let mut ok = Label::default();
                c.branch_if(Op::JumpIfReceiver, next_result, &mut ok);
                c.runtime_with(Runtime::ThrowIteratorResultNotAnObject, &[next_result], next_result);
                c.bind(&mut ok);
                let t = c.temp();
                c.get_named(t, next_result, "done");
                c.branch_if(Op::JumpIfTrue, t, &mut exit);
                c.release(t);
                c.get_named(next_result, next_result, "value");
                c.boolean(done, false);
                c.push_jump(labels, true, true);
                c.scoped(&Decls::for_head(&f.left), |c| {
                    c.disposing(Using::in_head(&f.left), |c| {
                        c.for_left(&f.left, next_result)?;
                        c.statement(&f.body)
                    })
                })?;
                c.loop_back(header);
                c.pop_jump();
                c.bind(&mut exit);
                Ok(())
            },
            |c, token| {
                c.finalize_iteration(rec, done, token, prediction);
                Ok(())
            },
        )?;
        self.release(src);
        Ok(())
    }

    /// The record of `src[Symbol.asyncIterator]()`, or of an async-from-sync wrapper of its sync iterator.
    pub(super) fn async_iterate(&mut self, src: Reg) -> Reg {
        let rec = self.temps(3);
        let method = rec.offset(1);
        let mut sync = Label::default();
        let mut got = Label::default();
        let k = self.constant(Constant::AsyncIteratorSymbol);
        self.load_const(method, k);
        self.op(Op::GetKeyed, method, src, method);
        self.branch_if(Op::JumpIfNullish, method, &mut sync);
        self.call_with(rec, method, Some(src), &[]);
        self.branch_if(Op::JumpIfReceiver, rec, &mut got);
        self.runtime0(Runtime::ThrowSymbolAsyncIteratorInvalid);
        self.bind(&mut sync);
        self.op(Op::GetIterator, rec, src, Reg(0));
        self.runtime_with(Runtime::InlineCreateAsyncFromSyncIterator, &[rec], rec);
        self.bind(&mut got);
        self.get_named(method, rec, "next");
        rec
    }

    /// The finalizer of `for await`: closes the iterator unless it is done, keeping a throw completion's exception.
    fn finalize_iteration(&mut self, rec: Reg, done: Reg, token: Reg, prediction: CatchPrediction) {
        let mut is_done = Label::default();
        self.branch_if(Op::JumpIfTrue, done, &mut is_done);
        let mut closed = Label::default();
        let _ = self.try_catch(
            prediction,
            |c| {
                let m = c.temp();
                c.get_named(m, rec, "return");
                c.branch_if(Op::JumpIfNullish, m, &mut closed);
                c.call_with(m, m, Some(rec), &[]);
                c.await_value(m, m);
                c.branch_if(Op::JumpIfReceiver, m, &mut closed);
                c.runtime_with(Runtime::ThrowIteratorResultNotAnObject, &[m], m);
                c.release(m);
                Ok(())
            },
            |c, ex| {
                let mut suppress = Label::default();
                c.e().branch(Op::JumpIfEqImm, token.0, Self::imm(COMPLETION_THROW), &mut suppress);
                c.op(Op::ReThrow, Reg(0), ex, Reg(0));
                c.bind(&mut suppress);
                Ok(())
            },
        );
        self.bind(&mut closed);
        self.bind(&mut is_done);
    }

    pub(super) fn for_in(&mut self, f: &'a ForInStatement<'a>) -> Result<(), Error> {
        let labels = self.take_labels();
        let mut exit = Label::default();
        // `for (var a = 1 in b)`.
        if let ForStatementLeft::VariableDeclaration(d) = &f.left
            && d.declarations.iter().any(|v| v.init.is_some())
        {
            self.declaration(d)?;
        }
        let receiver = self.temp();
        self.for_right(&f.left, &f.right, receiver)?;
        self.branch_if(Op::JumpIfNullish, receiver, &mut exit);
        self.op(Op::ToObject, receiver, receiver, Reg(0));
        // The enumeration state: cache type, cache array, length, index.
        let state = self.temps(4);
        let enumeration = self.temp();
        self.op(Op::ForInEnumerate, enumeration, receiver, Reg(0));
        self.op(Op::ForInPrepare, state, enumeration, Reg(0));
        let (length, index) = (state.offset(2), state.offset(3));
        self.int(index, 0);
        let v = self.temp();
        let header = self.e().loop_header();
        self.e().branch(Op::JumpIfForInDone, index.0, length.0, &mut exit);
        self.op(Op::ForInNext, v, receiver, state);
        self.push_jump(labels, true, true);
        let mut skip = Label::default();
        self.branch_if(Op::JumpIfUndefined, v, &mut skip);
        self.scoped(&Decls::for_head(&f.left), |c| {
            c.for_left(&f.left, v)?;
            c.statement(&f.body)
        })?;
        self.bind(&mut skip);
        self.bind_continues();
        self.op_n(Op::AddImm, index, index, 1);
        self.e().branch_back(Op::JumpLoop, 0, 0, header);
        self.pop_jump();
        self.bind(&mut exit);
        self.release(receiver);
        Ok(())
    }
}
