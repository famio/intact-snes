//! The program the sound module starts with: it takes programs and samples from the console over the four ports.
//!
//! It is a program of our own that speaks the same protocol as the console's. Of its layout only the entry
//! points are given from outside: $FFC0 (the reset vector) and $FFC9, where some games jump to get back to the wait for
//! a sender. And the first byte is $CD, which programs look for at $FFC0 to know that the boot program is
//! switched on again before they jump to it (blargg's tests do).

/// The 64 bytes seen at $FFC0-$FFFF.
///
/// Ports: $F4 counts and answers, $F5 is the command or the data, $F6/$F7 the address. $00/$01 points to the
/// 256 bytes now being filled, and Y is the place in them, which is also the number the sender is to show next.
#[rustfmt::skip]
pub const BOOT: [u8; 64] = [
    // reset:                                Empty $00-$EF, upwards.
    0xCD, 0x00,       // FFC0  MOV X,#$00
    0x20,             // FFC2  CLRP          direct page 0, whoever jumped here
    0x7D,             // FFC3  MOV A,X
    // empty:
    0xAF,             // FFC4  MOV (X)+,A
    0xC8, 0xF0,       // FFC5  CMP X,#$F0
    0xD0, 0xFB,       // FFC7  BNE empty
    // ready:                                Also entered from outside, so nothing is taken for granted.
    0x20,             // FFC9  CLRP
    0xCD, 0xEF,       // FFCA  MOV X,#$EF
    0xBD,             // FFCC  MOV SP,X
    0xE8, 0xAA,       // FFCD  MOV A,#$AA
    0x8D, 0xBB,       // FFCF  MOV Y,#$BB
    0xDA, 0xF4,       // FFD1  MOVW $F4,YA   both ports at once
    0xE8, 0xCC,       // FFD3  MOV A,#$CC
    // hello:
    0x2E, 0xF4, 0xFD, // FFD5  CBNE $F4,hello
    // command:
    0xBA, 0xF6,       // FFD8  MOVW YA,$F6
    0xDA, 0x00,       // FFDA  MOVW $00,YA
    0xBA, 0xF4,       // FFDC  MOVW YA,$F4   A = the sender's number, Y = the command
    0xC4, 0xF4,       // FFDE  MOV $F4,A     the answer
    0xDD,             // FFE0  MOV A,Y
    0xD0, 0x04,       // FFE1  BNE block
    0x5D,             // FFE3  MOV X,A       here A, X and Y are all 0
    0x1F, 0x00, 0x00, // FFE4  JMP [!$0000+X]
    // block:                                The first byte comes with number 0.
    0xEB, 0xF4,       // FFE7  MOV Y,$F4
    0xD0, 0xFC,       // FFE9  BNE block
    // other:                                A number ahead of ours is a command; one behind is the last byte's.
    0x30, 0xEB,       // FFEB  BMI command
    // next:
    0x7E, 0xF4,       // FFED  CMP Y,$F4
    0xD0, 0xFA,       // FFEF  BNE other
    0xE4, 0xF5,       // FFF1  MOV A,$F5
    0xD7, 0x00,       // FFF3  MOV [$00]+Y,A
    0xCB, 0xF4,       // FFF5  MOV $F4,Y     the answer, once the byte is there
    0xFC,             // FFF7  INC Y
    0xD0, 0xF3,       // FFF8  BNE next
    0xAB, 0x01,       // FFFA  INC $01
    0x2F, 0xEF,       // FFFC  BRA next
    0xC0, 0xFF,       // FFFE  the reset vector: $FFC0
];
