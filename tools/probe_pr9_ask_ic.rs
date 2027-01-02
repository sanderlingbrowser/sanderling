#[cfg(test)]
pub(crate) fn pr9_ask_ic() {
    use core::mem::offset_of;
    let seen=CallSeen::Function(FuncId(0x7269));
    let CallSeen::Function(ref id)=seen else {unreachable!()};
    let of_id = id as *const _ as usize - &raw const seen as usize;
    let kinds=[CallSeen::None,seen,CallSeen::Bound(FuncId(0x7269)),CallSeen::Native(0x7269),CallSeen::Many];
    let tags=kinds.map(|v| unsafe { *(&raw const v).cast::<u8>() });
    assert!(tags.iter().enumerate().all(|(i,n)|!tags[..i].contains(n)));
    println!("IC offset={} ic_count={} id={} none={} func={} bound={} native={} many={}",offset_of!(CallIc,0),offset_of!(CallIc,1),of_id,tags[0],tags[1],tags[2],tags[3],tags[4]);
}
