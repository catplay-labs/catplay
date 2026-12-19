// Fixed-size FFT kernels with wrapping integer arithmetic.
#[allow(unused_assignments, non_snake_case)]
fn fft_4(x: &mut [W<i32>]) {
    let mut a00 = W(0);
    let mut a10 = W(0);
    let mut a20 = W(0);
    let mut a30 = W(0);
    let mut tmp0 = W(0);
    let mut tmp1 = W(0);

    a00 = (x[0] + x[4]) >> 1;
    a10 = (x[2] + x[6]) >> 1;
    a20 = (x[1] + x[5]) >> 1;
    a30 = (x[3] + x[7]) >> 1;

    x[0] = a00 + a10;
    x[1] = a20 + a30;

    tmp0 = a00 - x[4];
    tmp1 = a20 - x[5];

    x[4] = a00 - a10;
    x[5] = a20 - a30;

    a10 -= x[6];
    a30 -= x[7];

    x[2] = tmp0 + a30;
    x[6] = tmp0 - a30;
    x[3] = tmp1 - a10;
    x[7] = tmp1 + a10;
}
#[allow(unused_assignments, non_snake_case)]
fn fft5(pDat: &mut [W<i32>]) {
    let mut r1 = W(0);
    let mut r2 = W(0);
    let mut r3 = W(0);
    let mut r4 = W(0);
    let mut s1 = W(0);
    let mut s2 = W(0);
    let mut s3 = W(0);
    let mut s4 = W(0);
    let mut t = W(0);

    r1 = (pDat[2] + pDat[8]) >> 1;
    r4 = (pDat[2] - pDat[8]) >> 1;
    r3 = (pDat[4] + pDat[6]) >> 1;
    r2 = (pDat[4] - pDat[6]) >> 1;
    t = mulw(r1 - r3, C54);
    r1 += r3;
    pDat[0] = (pDat[0] >> 1) + r1;

    r1 = pDat[0] + (mulw_div2(r1, C55) << (2));
    r3 = r1 - t;
    r1 += t;
    t = mulw(r4 + r2, C51);

    r4 = t + (mulw_div2(r4, C52) << (2));
    r2 = t + mulw(r2, C53);

    s1 = (pDat[3] + pDat[9]) >> 1;
    s4 = (pDat[3] - pDat[9]) >> 1;
    s3 = (pDat[5] + pDat[7]) >> 1;
    s2 = (pDat[5] - pDat[7]) >> 1;
    t = mulw(s1 - s3, C54);
    s1 += s3;
    pDat[1] = (pDat[1] >> 1) + s1;

    s1 = pDat[1] + (mulw_div2(s1, C55) << (2));
    s3 = s1 - t;
    s1 += t;
    t = mulw(s4 + s2, C51);

    s4 = t + (mulw_div2(s4, C52) << (2));
    s2 = t + mulw(s2, C53);

    pDat[2] = r1 + s2;
    pDat[8] = r1 - s2;
    pDat[4] = r3 - s4;
    pDat[6] = r3 + s4;

    pDat[3] = s1 - r2;
    pDat[9] = s1 + r2;
    pDat[5] = s3 + r4;
    pDat[7] = s3 - r4;
}
#[allow(unused_assignments, non_snake_case)]
fn fft_8(x: &mut [W<i32>]) {
    let w_PiFOURTH = [0x5a82i16; 2];

    let mut a00 = W(0);
    let mut a10 = W(0);
    let mut a20 = W(0);
    let mut a30 = W(0);
    let mut y = [W(0); 16];

    a00 = (x[0] + x[8]) >> 1;
    a10 = x[4] + x[12];
    a20 = (x[1] + x[9]) >> 1;
    a30 = x[5] + x[13];

    y[0] = a00 + (a10 >> 1);
    y[4] = a00 - (a10 >> 1);
    y[1] = a20 + (a30 >> 1);
    y[5] = a20 - (a30 >> 1);

    a00 -= x[8];
    a10 = (a10 >> 1) - x[12];
    a20 -= x[9];
    a30 = (a30 >> 1) - x[13];

    y[2] = a00 + a30;
    y[6] = a00 - a30;
    y[3] = a20 - a10;
    y[7] = a20 + a10;

    a00 = (x[2] + x[10]) >> 1;
    a10 = x[6] + x[14];
    a20 = (x[3] + x[11]) >> 1;
    a30 = x[7] + x[15];

    y[8] = a00 + (a10 >> 1);
    y[12] = a00 - (a10 >> 1);
    y[9] = a20 + (a30 >> 1);
    y[13] = a20 - (a30 >> 1);

    a00 -= x[10];
    a10 = (a10 >> 1) - x[14];
    a20 -= x[11];
    a30 = (a30 >> 1) - x[15];

    y[10] = a00 + a30;
    y[14] = a00 - a30;
    y[11] = a20 - a10;
    y[15] = a20 + a10;

    let mut vr = W(0);
    let mut vi = W(0);
    let mut ur = W(0);
    let mut ui = W(0);

    ur = y[0] >> 1;
    ui = y[1] >> 1;
    vr = y[8];
    vi = y[9];
    x[0] = ur + (vr >> 1);
    x[1] = ui + (vi >> 1);
    x[8] = ur - (vr >> 1);
    x[9] = ui - (vi >> 1);

    ur = y[4] >> 1;
    ui = y[5] >> 1;
    vi = y[12];
    vr = y[13];
    x[4] = ur + (vr >> 1);
    x[5] = ui - (vi >> 1);
    x[12] = ur - (vr >> 1);
    x[13] = ui + (vi >> 1);

    ur = y[10];
    ui = y[11];

    (vi, vr) = cmulw_q15_div2(ui, ur, w_PiFOURTH);

    ur = y[2];
    ui = y[3];
    x[2] = (ur >> 1) + vr;
    x[3] = (ui >> 1) + vi;
    x[10] = (ur >> 1) - vr;
    x[11] = (ui >> 1) - vi;

    ur = y[14];
    ui = y[15];

    (vr, vi) = cmulw_q15_div2(ui, ur, w_PiFOURTH);

    ur = y[6];
    ui = y[7];
    x[6] = (ur >> 1) + vr;
    x[7] = (ui >> 1) - vi;
    x[14] = (ur >> 1) - vr;
    x[15] = (ui >> 1) + vi;
}
#[allow(unused_assignments, non_snake_case)]
fn fft_16(x: &mut [W<i32>]) {
    let mut vr = W(0);
    let mut ur = W(0);
    let mut vr2 = W(0);
    let mut ur2 = W(0);
    let mut vr3 = W(0);
    let mut ur3 = W(0);
    let mut vr4 = W(0);
    let mut ur4 = W(0);
    let mut vi = W(0);
    let mut ui = W(0);
    let mut vi2 = W(0);
    let mut ui2 = W(0);
    let mut vi3 = W(0);
    let mut ui3 = W(0);

    vr = (x[0] >> 1) + (x[16] >> 1);
    ur = (x[1] >> 1) + (x[17] >> 1);
    vi = (x[8] >> SHIFT_A) + (x[24] >> SHIFT_A);
    ui = (x[9] >> SHIFT_A) + (x[25] >> SHIFT_A);
    x[0] = vr + (vi >> SHIFT_B);
    x[1] = ur + (ui >> SHIFT_B);

    vr2 = (x[4] >> 1) + (x[20] >> 1);
    ur2 = (x[5] >> 1) + (x[21] >> 1);

    x[4] = vr - (vi >> SHIFT_B);
    x[5] = ur - (ui >> SHIFT_B);
    vr -= x[16];
    vi = (vi >> SHIFT_B) - x[24];
    ur -= x[17];
    ui = (ui >> SHIFT_B) - x[25];

    vr3 = (x[2] >> 1) + (x[18] >> 1);
    ur3 = (x[3] >> 1) + (x[19] >> 1);

    x[2] = ui + vr;
    x[3] = ur - vi;

    vr4 = (x[6] >> 1) + (x[22] >> 1);
    ur4 = (x[7] >> 1) + (x[23] >> 1);

    x[6] = vr - ui;
    x[7] = vi + ur;

    vi2 = (x[12] >> SHIFT_A) + (x[28] >> SHIFT_A);
    ui2 = (x[13] >> SHIFT_A) + (x[29] >> SHIFT_A);
    x[8] = vr2 + (vi2 >> SHIFT_B);
    x[9] = ur2 + (ui2 >> SHIFT_B);
    x[12] = vr2 - (vi2 >> SHIFT_B);
    x[13] = ur2 - (ui2 >> SHIFT_B);
    vr2 -= x[20];
    ur2 -= x[21];
    vi2 = (vi2 >> SHIFT_B) - x[28];
    ui2 = (ui2 >> SHIFT_B) - x[29];

    vi = (x[10] >> SHIFT_A) + (x[26] >> SHIFT_A);
    ui = (x[11] >> SHIFT_A) + (x[27] >> SHIFT_A);

    x[10] = ui2 + vr2;
    x[11] = ur2 - vi2;

    vi3 = (x[14] >> SHIFT_A) + (x[30] >> SHIFT_A);
    ui3 = (x[15] >> SHIFT_A) + (x[31] >> SHIFT_A);

    x[14] = vr2 - ui2;
    x[15] = vi2 + ur2;

    x[16] = vr3 + (vi >> SHIFT_B);
    x[17] = ur3 + (ui >> SHIFT_B);
    x[20] = vr3 - (vi >> SHIFT_B);
    x[21] = ur3 - (ui >> SHIFT_B);
    vr3 -= x[18];
    ur3 -= x[19];
    vi = (vi >> SHIFT_B) - x[26];
    ui = (ui >> SHIFT_B) - x[27];
    x[18] = ui + vr3;
    x[19] = ur3 - vi;

    x[24] = vr4 + (vi3 >> SHIFT_B);
    x[28] = vr4 - (vi3 >> SHIFT_B);
    x[25] = ur4 + (ui3 >> SHIFT_B);
    x[29] = ur4 - (ui3 >> SHIFT_B);
    vr4 -= x[22];
    ur4 -= x[23];

    x[22] = vr3 - ui;
    x[23] = vi + ur3;

    vi3 = (vi3 >> SHIFT_B) - x[30];
    ui3 = (ui3 >> SHIFT_B) - x[31];
    x[26] = ui3 + vr4;
    x[30] = vr4 - ui3;
    x[27] = ur4 - vi3;
    x[31] = vi3 + ur4;

    vr = x[8];
    vi = x[9];
    ur = x[0] >> 1;
    ui = x[1] >> 1;
    x[0] = ur + (vr >> 1);
    x[1] = ui + (vi >> 1);
    x[8] = ur - (vr >> 1);
    x[9] = ui - (vi >> 1);

    vr = x[13];
    vi = x[12];
    ur = x[4] >> 1;
    ui = x[5] >> 1;
    x[4] = ur + (vr >> 1);
    x[5] = ui - (vi >> 1);
    x[12] = ur - (vr >> 1);
    x[13] = ui + (vi >> 1);

    vr = x[24];
    vi = x[25];
    ur = x[16] >> 1;
    ui = x[17] >> 1;
    x[16] = ur + (vr >> 1);
    x[17] = ui + (vi >> 1);
    x[24] = ur - (vr >> 1);
    x[25] = ui - (vi >> 1);

    vr = x[29];
    vi = x[28];
    ur = x[20] >> 1;
    ui = x[21] >> 1;
    x[20] = ur + (vr >> 1);
    x[21] = ui - (vi >> 1);
    x[28] = ur - (vr >> 1);
    x[29] = ui + (vi >> 1);

    (vi, vr) = sumdiff(x[10], x[11]);

    ur = x[2];
    ui = x[3];
    x[2] = (ur >> 1) + vr;
    x[3] = (ui >> 1) + vi;
    x[10] = (ur >> 1) - vr;
    x[11] = (ui >> 1) - vi;

    (vr, vi) = sumdiff(x[14], x[15]);
    ur = x[6];
    ui = x[7];
    x[6] = (ur >> 1) + vr;
    x[7] = (ui >> 1) - vi;
    x[14] = (ur >> 1) - vr;
    x[15] = (ui >> 1) + vi;

    (vi, vr) = sumdiff(x[26], x[27]);
    ur = x[18];
    ui = x[19];
    x[18] = (ur >> 1) + vr;
    x[19] = (ui >> 1) + vi;
    x[26] = (ur >> 1) - vr;
    x[27] = (ui >> 1) - vi;

    (vr, vi) = sumdiff(x[30], x[31]);
    ur = x[22];
    ui = x[23];
    x[22] = (ur >> 1) + vr;
    x[23] = (ui >> 1) - vi;
    x[30] = (ur >> 1) - vr;
    x[31] = (ui >> 1) + vi;

    vr = x[16];
    vi = x[17];
    ur = x[0] >> 1;
    ui = x[1] >> 1;
    x[0] = ur + (vr >> 1);
    x[1] = ui + (vi >> 1);
    x[16] = ur - (vr >> 1);
    x[17] = ui - (vi >> 1);

    vi = x[24];
    vr = x[25];
    ur = x[8] >> 1;
    ui = x[9] >> 1;
    x[8] = ur + (vr >> 1);
    x[9] = ui - (vi >> 1);
    x[24] = ur - (vr >> 1);
    x[25] = ui + (vi >> 1);

    (vi, vr) = cmulw_div2(x[19], x[18], fft16_w16[0]);
    ur = x[2];
    ui = x[3];
    x[2] = (ur >> 1) + vr;
    x[3] = (ui >> 1) + vi;
    x[18] = (ur >> 1) - vr;
    x[19] = (ui >> 1) - vi;

    (vr, vi) = cmulw_div2(x[27], x[26], fft16_w16[0]);
    ur = x[10];
    ui = x[11];
    x[10] = (ur >> 1) + vr;
    x[11] = (ui >> 1) - vi;
    x[26] = (ur >> 1) - vr;
    x[27] = (ui >> 1) + vi;

    (vi, vr) = sumdiff(x[20], x[21]);
    ur = x[4];
    ui = x[5];
    x[4] = (ur >> 1) + vr;
    x[5] = (ui >> 1) + vi;
    x[20] = (ur >> 1) - vr;
    x[21] = (ui >> 1) - vi;

    (vr, vi) = sumdiff(x[28], x[29]);
    ur = x[12];
    ui = x[13];
    x[12] = (ur >> 1) + vr;
    x[13] = (ui >> 1) - vi;
    x[28] = (ur >> 1) - vr;
    x[29] = (ui >> 1) + vi;

    (vi, vr) = cmulw_div2(x[23], x[22], fft16_w16[1]);
    ur = x[6];
    ui = x[7];
    x[6] = (ur >> 1) + vr;
    x[7] = (ui >> 1) + vi;
    x[22] = (ur >> 1) - vr;
    x[23] = (ui >> 1) - vi;

    (vr, vi) = cmulw_div2(x[31], x[30], fft16_w16[1]);
    ur = x[14];
    ui = x[15];
    x[14] = (ur >> 1) + vr;
    x[15] = (ui >> 1) - vi;
    x[30] = (ur >> 1) - vr;
    x[31] = (ui >> 1) + vi;
}
#[allow(unused_assignments, non_snake_case)]
fn fft_32(_x: &mut [W<i32>]) {
    {
        let x = &mut *_x;
        let mut vi = W(0);
        let mut ui = W(0);
        let mut vi2 = W(0);
        let mut ui2 = W(0);
        let mut vi3 = W(0);
        let mut ui3 = W(0);
        let mut vr = W(0);
        let mut ur = W(0);
        let mut vr2 = W(0);
        let mut ur2 = W(0);
        let mut vr3 = W(0);
        let mut ur3 = W(0);
        let mut vr4 = W(0);
        let mut ur4 = W(0);

        vr = (x[0] + x[32]) >> 1;
        ur = (x[1] + x[33]) >> 1;
        vi = (x[16] + x[48]) >> SHIFT_A;
        ui = (x[17] + x[49]) >> SHIFT_A;

        x[0] = vr + (vi >> SHIFT_B);
        x[1] = ur + (ui >> SHIFT_B);

        vr2 = (x[4] + x[36]) >> 1;
        ur2 = (x[5] + x[37]) >> 1;

        x[4] = vr - (vi >> SHIFT_B);
        x[5] = ur - (ui >> SHIFT_B);

        vr -= x[32];
        ur -= x[33];
        vi = (vi >> SHIFT_B) - x[48];
        ui = (ui >> SHIFT_B) - x[49];

        vr3 = (x[2] + x[34]) >> 1;
        ur3 = (x[3] + x[35]) >> 1;

        x[2] = ui + vr;
        x[3] = ur - vi;

        vr4 = (x[6] + x[38]) >> 1;
        ur4 = (x[7] + x[39]) >> 1;

        x[6] = vr - ui;
        x[7] = vi + ur;

        vi = (x[20] + x[52]) >> SHIFT_A;
        ui = (x[21] + x[53]) >> SHIFT_A;

        x[16] = vr2 + (vi >> SHIFT_B);
        x[17] = ur2 + (ui >> SHIFT_B);
        x[20] = vr2 - (vi >> SHIFT_B);
        x[21] = ur2 - (ui >> SHIFT_B);

        vr2 -= x[36];
        ur2 -= x[37];
        vi = (vi >> SHIFT_B) - x[52];
        ui = (ui >> SHIFT_B) - x[53];

        vi2 = (x[18] + x[50]) >> SHIFT_A;
        ui2 = (x[19] + x[51]) >> SHIFT_A;

        x[18] = ui + vr2;
        x[19] = ur2 - vi;

        vi3 = (x[22] + x[54]) >> SHIFT_A;
        ui3 = (x[23] + x[55]) >> SHIFT_A;

        x[22] = vr2 - ui;
        x[23] = vi + ur2;

        x[32] = vr3 + (vi2 >> SHIFT_B);
        x[33] = ur3 + (ui2 >> SHIFT_B);
        x[36] = vr3 - (vi2 >> SHIFT_B);
        x[37] = ur3 - (ui2 >> SHIFT_B);

        vr3 -= x[34];
        ur3 -= x[35];
        vi2 = (vi2 >> SHIFT_B) - x[50];
        ui2 = (ui2 >> SHIFT_B) - x[51];

        x[34] = ui2 + vr3;
        x[35] = ur3 - vi2;

        x[48] = vr4 + (vi3 >> SHIFT_B);
        x[52] = vr4 - (vi3 >> SHIFT_B);
        x[49] = ur4 + (ui3 >> SHIFT_B);
        x[53] = ur4 - (ui3 >> SHIFT_B);

        vr4 -= x[38];
        ur4 -= x[39];

        x[38] = vr3 - ui2;
        x[39] = vi2 + ur3;

        vi3 = (vi3 >> SHIFT_B) - x[54];
        ui3 = (ui3 >> SHIFT_B) - x[55];

        x[50] = ui3 + vr4;
        x[54] = vr4 - ui3;
        x[51] = ur4 - vi3;
        x[55] = vi3 + ur4;

        vr = (x[8] + x[40]) >> 1;
        ur = (x[9] + x[41]) >> 1;
        vi = (x[24] + x[56]) >> SHIFT_A;
        ui = (x[25] + x[57]) >> SHIFT_A;

        x[8] = vr + (vi >> SHIFT_B);
        x[9] = ur + (ui >> SHIFT_B);

        vr2 = (x[12] + x[44]) >> 1;
        ur2 = (x[13] + x[45]) >> 1;

        x[12] = vr - (vi >> SHIFT_B);
        x[13] = ur - (ui >> SHIFT_B);

        vr -= x[40];
        ur -= x[41];
        vi = (vi >> SHIFT_B) - x[56];
        ui = (ui >> SHIFT_B) - x[57];

        vr3 = (x[10] + x[42]) >> 1;
        ur3 = (x[11] + x[43]) >> 1;

        x[10] = ui + vr;
        x[11] = ur - vi;

        vr4 = (x[14] + x[46]) >> 1;
        ur4 = (x[15] + x[47]) >> 1;

        x[14] = vr - ui;
        x[15] = vi + ur;

        vi = (x[28] + x[60]) >> SHIFT_A;
        ui = (x[29] + x[61]) >> SHIFT_A;

        x[24] = vr2 + (vi >> SHIFT_B);
        x[28] = vr2 - (vi >> SHIFT_B);
        x[25] = ur2 + (ui >> SHIFT_B);
        x[29] = ur2 - (ui >> SHIFT_B);

        vr2 -= x[44];
        ur2 -= x[45];
        vi = (vi >> SHIFT_B) - x[60];
        ui = (ui >> SHIFT_B) - x[61];

        vi2 = (x[26] + x[58]) >> SHIFT_A;
        ui2 = (x[27] + x[59]) >> SHIFT_A;

        x[26] = ui + vr2;
        x[27] = ur2 - vi;

        vi3 = (x[30] + x[62]) >> SHIFT_A;
        ui3 = (x[31] + x[63]) >> SHIFT_A;

        x[30] = vr2 - ui;
        x[31] = vi + ur2;

        x[40] = vr3 + (vi2 >> SHIFT_B);
        x[44] = vr3 - (vi2 >> SHIFT_B);
        x[41] = ur3 + (ui2 >> SHIFT_B);
        x[45] = ur3 - (ui2 >> SHIFT_B);

        vr3 -= x[42];
        ur3 -= x[43];
        vi2 = (vi2 >> SHIFT_B) - x[58];
        ui2 = (ui2 >> SHIFT_B) - x[59];

        x[42] = ui2 + vr3;
        x[43] = ur3 - vi2;

        x[56] = vr4 + (vi3 >> SHIFT_B);
        x[60] = vr4 - (vi3 >> SHIFT_B);
        x[57] = ur4 + (ui3 >> SHIFT_B);
        x[61] = ur4 - (ui3 >> SHIFT_B);

        vr4 -= x[46];
        ur4 -= x[47];

        x[46] = vr3 - ui2;
        x[47] = vi2 + ur3;

        vi3 = (vi3 >> SHIFT_B) - x[62];
        ui3 = (ui3 >> SHIFT_B) - x[63];

        x[58] = ui3 + vr4;
        x[62] = vr4 - ui3;
        x[59] = ur4 - vi3;
        x[63] = vi3 + ur4;
    }

    {
        for xt in _x.as_chunks_mut::<16>().0 {
            let mut vi = W(0);
            let mut ui = W(0);
            let mut vr = W(0);
            let mut ur = W(0);

            vr = xt[8];
            vi = xt[9];
            ur = xt[0] >> 1;
            ui = xt[1] >> 1;
            xt[0] = ur + (vr >> 1);
            xt[1] = ui + (vi >> 1);
            xt[8] = ur - (vr >> 1);
            xt[9] = ui - (vi >> 1);

            vr = xt[13];
            vi = xt[12];
            ur = xt[4] >> 1;
            ui = xt[5] >> 1;
            xt[4] = ur + (vr >> 1);
            xt[5] = ui - (vi >> 1);
            xt[12] = ur - (vr >> 1);
            xt[13] = ui + (vi >> 1);

            (vi, vr) = sumdiff(xt[10], xt[11]);
            ur = xt[2];
            ui = xt[3];
            xt[2] = (ur >> 1) + vr;
            xt[3] = (ui >> 1) + vi;
            xt[10] = (ur >> 1) - vr;
            xt[11] = (ui >> 1) - vi;

            (vr, vi) = sumdiff(xt[14], xt[15]);
            ur = xt[6];
            ui = xt[7];

            xt[6] = (ur >> 1) + vr;
            xt[7] = (ui >> 1) - vi;
            xt[14] = (ur >> 1) - vr;
            xt[15] = (ui >> 1) + vi;
        }
    }

    {
        let x = &mut *_x;
        let mut vi = W(0);
        let mut ui = W(0);
        let mut vr = W(0);
        let mut ur = W(0);

        vr = x[16];
        vi = x[17];
        ur = x[0] >> 1;
        ui = x[1] >> 1;
        x[0] = ur + (vr >> 1);
        x[1] = ui + (vi >> 1);
        x[16] = ur - (vr >> 1);
        x[17] = ui - (vi >> 1);

        vi = x[24];
        vr = x[25];
        ur = x[8] >> 1;
        ui = x[9] >> 1;
        x[8] = ur + (vr >> 1);
        x[9] = ui - (vi >> 1);
        x[24] = ur - (vr >> 1);
        x[25] = ui + (vi >> 1);

        vr = x[48];
        vi = x[49];
        ur = x[32] >> 1;
        ui = x[33] >> 1;
        x[32] = ur + (vr >> 1);
        x[33] = ui + (vi >> 1);
        x[48] = ur - (vr >> 1);
        x[49] = ui - (vi >> 1);

        vi = x[56];
        vr = x[57];
        ur = x[40] >> 1;
        ui = x[41] >> 1;
        x[40] = ur + (vr >> 1);
        x[41] = ui - (vi >> 1);
        x[56] = ur - (vr >> 1);
        x[57] = ui + (vi >> 1);

        (vi, vr) = cmulw_div2(x[19], x[18], fft32_w32[0]);
        ur = x[2];
        ui = x[3];
        x[2] = (ur >> 1) + vr;
        x[3] = (ui >> 1) + vi;
        x[18] = (ur >> 1) - vr;
        x[19] = (ui >> 1) - vi;

        (vr, vi) = cmulw_div2(x[27], x[26], fft32_w32[0]);
        ur = x[10];
        ui = x[11];
        x[10] = (ur >> 1) + vr;
        x[11] = (ui >> 1) - vi;
        x[26] = (ur >> 1) - vr;
        x[27] = (ui >> 1) + vi;

        (vi, vr) = cmulw_div2(x[51], x[50], fft32_w32[0]);
        ur = x[34];
        ui = x[35];
        x[34] = (ur >> 1) + vr;
        x[35] = (ui >> 1) + vi;
        x[50] = (ur >> 1) - vr;
        x[51] = (ui >> 1) - vi;

        (vr, vi) = cmulw_div2(x[59], x[58], fft32_w32[0]);
        ur = x[42];
        ui = x[43];
        x[42] = (ur >> 1) + vr;
        x[43] = (ui >> 1) - vi;
        x[58] = (ur >> 1) - vr;
        x[59] = (ui >> 1) + vi;

        (vi, vr) = sumdiff(x[20], x[21]);
        ur = x[4];
        ui = x[5];
        x[4] = (ur >> 1) + vr;
        x[5] = (ui >> 1) + vi;
        x[20] = (ur >> 1) - vr;
        x[21] = (ui >> 1) - vi;

        (vr, vi) = sumdiff(x[28], x[29]);
        ur = x[12];
        ui = x[13];
        x[12] = (ur >> 1) + vr;
        x[13] = (ui >> 1) - vi;
        x[28] = (ur >> 1) - vr;
        x[29] = (ui >> 1) + vi;

        (vi, vr) = sumdiff(x[52], x[53]);
        ur = x[36];
        ui = x[37];
        x[36] = (ur >> 1) + vr;
        x[37] = (ui >> 1) + vi;
        x[52] = (ur >> 1) - vr;
        x[53] = (ui >> 1) - vi;

        (vr, vi) = sumdiff(x[60], x[61]);
        ur = x[44];
        ui = x[45];
        x[44] = (ur >> 1) + vr;
        x[45] = (ui >> 1) - vi;
        x[60] = (ur >> 1) - vr;
        x[61] = (ui >> 1) + vi;

        (vi, vr) = cmulw_div2(x[23], x[22], fft32_w32[1]);
        ur = x[6];
        ui = x[7];
        x[6] = (ur >> 1) + vr;
        x[7] = (ui >> 1) + vi;
        x[22] = (ur >> 1) - vr;
        x[23] = (ui >> 1) - vi;

        (vr, vi) = cmulw_div2(x[31], x[30], fft32_w32[1]);
        ur = x[14];
        ui = x[15];
        x[14] = (ur >> 1) + vr;
        x[15] = (ui >> 1) - vi;
        x[30] = (ur >> 1) - vr;
        x[31] = (ui >> 1) + vi;

        (vi, vr) = cmulw_div2(x[55], x[54], fft32_w32[1]);
        ur = x[38];
        ui = x[39];
        x[38] = (ur >> 1) + vr;
        x[39] = (ui >> 1) + vi;
        x[54] = (ur >> 1) - vr;
        x[55] = (ui >> 1) - vi;

        (vr, vi) = cmulw_div2(x[63], x[62], fft32_w32[1]);
        ur = x[46];
        ui = x[47];

        x[46] = (ur >> 1) + vr;
        x[47] = (ui >> 1) - vi;
        x[62] = (ur >> 1) - vr;
        x[63] = (ui >> 1) + vi;

        vr = x[32];
        vi = x[33];
        ur = x[0] >> 1;
        ui = x[1] >> 1;
        x[0] = ur + (vr >> 1);
        x[1] = ui + (vi >> 1);
        x[32] = ur - (vr >> 1);
        x[33] = ui - (vi >> 1);

        vi = x[48];
        vr = x[49];
        ur = x[16] >> 1;
        ui = x[17] >> 1;
        x[16] = ur + (vr >> 1);
        x[17] = ui - (vi >> 1);
        x[48] = ur - (vr >> 1);
        x[49] = ui + (vi >> 1);

        (vi, vr) = cmulw_div2(x[35], x[34], fft32_w32[2]);
        ur = x[2];
        ui = x[3];
        x[2] = (ur >> 1) + vr;
        x[3] = (ui >> 1) + vi;
        x[34] = (ur >> 1) - vr;
        x[35] = (ui >> 1) - vi;

        (vr, vi) = cmulw_div2(x[51], x[50], fft32_w32[2]);
        ur = x[18];
        ui = x[19];
        x[18] = (ur >> 1) + vr;
        x[19] = (ui >> 1) - vi;
        x[50] = (ur >> 1) - vr;
        x[51] = (ui >> 1) + vi;

        (vi, vr) = cmulw_div2(x[37], x[36], fft32_w32[0]);
        ur = x[4];
        ui = x[5];
        x[4] = (ur >> 1) + vr;
        x[5] = (ui >> 1) + vi;
        x[36] = (ur >> 1) - vr;
        x[37] = (ui >> 1) - vi;

        (vr, vi) = cmulw_div2(x[53], x[52], fft32_w32[0]);
        ur = x[20];
        ui = x[21];
        x[20] = (ur >> 1) + vr;
        x[21] = (ui >> 1) - vi;
        x[52] = (ur >> 1) - vr;
        x[53] = (ui >> 1) + vi;

        (vi, vr) = cmulw_div2(x[39], x[38], fft32_w32[3]);
        ur = x[6];
        ui = x[7];
        x[6] = (ur >> 1) + vr;
        x[7] = (ui >> 1) + vi;
        x[38] = (ur >> 1) - vr;
        x[39] = (ui >> 1) - vi;

        (vr, vi) = cmulw_div2(x[55], x[54], fft32_w32[3]);
        ur = x[22];
        ui = x[23];
        x[22] = (ur >> 1) + vr;
        x[23] = (ui >> 1) - vi;
        x[54] = (ur >> 1) - vr;
        x[55] = (ui >> 1) + vi;

        (vi, vr) = sumdiff(x[40], x[41]);
        ur = x[8];
        ui = x[9];
        x[8] = (ur >> 1) + vr;
        x[9] = (ui >> 1) + vi;
        x[40] = (ur >> 1) - vr;
        x[41] = (ui >> 1) - vi;

        (vr, vi) = sumdiff(x[56], x[57]);
        ur = x[24];
        ui = x[25];
        x[24] = (ur >> 1) + vr;
        x[25] = (ui >> 1) - vi;
        x[56] = (ur >> 1) - vr;
        x[57] = (ui >> 1) + vi;

        (vi, vr) = cmulw_div2(x[43], x[42], fft32_w32[4]);
        ur = x[10];
        ui = x[11];

        x[10] = (ur >> 1) + vr;
        x[11] = (ui >> 1) + vi;
        x[42] = (ur >> 1) - vr;
        x[43] = (ui >> 1) - vi;

        (vr, vi) = cmulw_div2(x[59], x[58], fft32_w32[4]);
        ur = x[26];
        ui = x[27];
        x[26] = (ur >> 1) + vr;
        x[27] = (ui >> 1) - vi;
        x[58] = (ur >> 1) - vr;
        x[59] = (ui >> 1) + vi;

        (vi, vr) = cmulw_div2(x[45], x[44], fft32_w32[1]);
        ur = x[12];
        ui = x[13];
        x[12] = (ur >> 1) + vr;
        x[13] = (ui >> 1) + vi;
        x[44] = (ur >> 1) - vr;
        x[45] = (ui >> 1) - vi;

        (vr, vi) = cmulw_div2(x[61], x[60], fft32_w32[1]);
        ur = x[28];
        ui = x[29];
        x[28] = (ur >> 1) + vr;
        x[29] = (ui >> 1) - vi;
        x[60] = (ur >> 1) - vr;
        x[61] = (ui >> 1) + vi;

        (vi, vr) = cmulw_div2(x[47], x[46], fft32_w32[5]);
        ur = x[14];
        ui = x[15];
        x[14] = (ur >> 1) + vr;
        x[15] = (ui >> 1) + vi;
        x[46] = (ur >> 1) - vr;
        x[47] = (ui >> 1) - vi;

        (vr, vi) = cmulw_div2(x[63], x[62], fft32_w32[5]);
        ur = x[30];
        ui = x[31];
        x[30] = (ur >> 1) + vr;
        x[31] = (ui >> 1) - vi;
        x[62] = (ur >> 1) - vr;
        x[63] = (ui >> 1) + vi;
    }
}
