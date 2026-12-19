use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::{Attribute, Data, DeriveInput, Fields, Ident, LitStr, Path, Type};

#[derive(Default)]
struct Options {
    rename: Option<String>,
    default: bool,
    other: bool,
    untagged: bool,
    repr: bool,
    external: bool,
    encode_only: bool,
    skip: Option<Path>,
    with: Option<Path>,
    read: Option<Path>,
}

fn options(attrs: &[Attribute]) -> syn::Result<Options> {
    let mut o = Options::default();
    for a in attrs.iter().filter(|a| a.path().is_ident("plist")) {
        a.parse_nested_meta(|m| {
            if m.path.is_ident("rename") {
                o.rename = Some(m.value()?.parse::<LitStr>()?.value())
            } else if m.path.is_ident("default") {
                o.default = true
            } else if m.path.is_ident("other") {
                o.other = true
            } else if m.path.is_ident("untagged") {
                o.untagged = true
            } else if m.path.is_ident("external") {
                o.external = true
            } else if m.path.is_ident("repr") {
                o.repr = true
            } else if m.path.is_ident("encode_only") {
                o.encode_only = true
            } else if m.path.is_ident("skip_serializing_if") {
                o.skip = Some(m.value()?.parse::<LitStr>()?.parse()?)
            } else if m.path.is_ident("with") {
                o.with = Some(m.value()?.parse::<LitStr>()?.parse()?)
            } else if m.path.is_ident("deserialize_with") {
                o.read = Some(m.value()?.parse::<LitStr>()?.parse()?)
            } else {
                return Err(m.error("unsupported plist attribute"));
            }
            Ok(())
        })?;
    }
    Ok(o)
}

fn field_name(name: &Ident) -> String {
    let mut upper = false;
    name.to_string()
        .trim_start_matches("r#")
        .chars()
        .filter_map(|c| {
            if c == '_' {
                upper = true;
                None
            } else if core::mem::take(&mut upper) {
                Some(c.to_ascii_uppercase())
            } else {
                Some(c)
            }
        })
        .collect()
}

pub fn expand(item: DeriveInput) -> syn::Result<TokenStream> {
    let opts = options(&item.attrs)?;
    let name = &item.ident;
    let mut encode_generics = item.generics.clone();
    for param in encode_generics.type_params_mut() {
        param.bounds.push(syn::parse_quote!(__p::Encode));
    }
    let (generics, types, bounds) = encode_generics.split_for_impl();
    let mut decode_generics = item.generics.clone();
    let lifetime = if let Some(l) = item.generics.lifetimes().next() {
        l.lifetime.clone()
    } else {
        decode_generics.params.push(syn::parse_quote!('__input));
        syn::parse_quote!('__input)
    };
    for param in decode_generics.type_params_mut() {
        param.bounds.push(syn::parse_quote!(__p::Decode<#lifetime>));
    }
    if matches!(item.data, Data::Struct(_)) {
        decode_generics
            .make_where_clause()
            .predicates
            .push(syn::parse_quote!(Self: Default));
    }
    let (dg, _, decode_bounds) = decode_generics.split_for_impl();
    let (metadata, write, read) = match &item.data {
        Data::Struct(s) => structure(&s.fields)?,
        Data::Enum(e) => enumeration(&item, e, &opts)?,
        _ => return Err(syn::Error::new_spanned(name, "unsupported plist union")),
    };
    let decode = (!opts.encode_only).then(|| {
        quote! {
            impl #dg __p::Decode<#lifetime> for #name #types #decode_bounds{
                fn decode(input:__p::Input<#lifetime>)->Result<Self,__p::Error>{#read}
            }
        }
    });
    Ok(quote! {const _:()={
        use ::catplay_plist::codec as __p;
        #metadata
        impl #generics __p::Encode for #name #types #bounds {
            fn encode<__B:__p::Builder>(&self,b:&mut __B,mode:__p::Mode)->Result<Option<__B::Item>,__p::EncodeError>{#write}
        }
        #decode
    };})
}

type Parts = (TokenStream, TokenStream, TokenStream);
fn structure(fields: &Fields) -> syn::Result<Parts> {
    if let Fields::Unnamed(f) = fields {
        if f.unnamed.len() != 1 {
            return Err(syn::Error::new_spanned(f, "expected a plist newtype"));
        }
        return Ok((
            quote!(),
            quote!(__p::Encode::encode(&self.0, b, mode)),
            quote!(input.decode().map(Self)),
        ));
    }
    let mut metadata = Vec::new();
    let mut ids = Vec::new();
    let mut write = Vec::new();
    let mut read = Vec::new();
    for (n, f) in fields.iter().enumerate() {
        let id = format_ident!("F{n}");
        let member = f.ident.as_ref().unwrap();
        let o = options(&f.attrs)?;
        let key = o.rename.unwrap_or_else(|| field_name(member));
        let optional = matches!(&f.ty,Type::Path(t) if t.path.segments.last().is_some_and(|s|s.ident=="Option"));
        let required = !(o.default || optional);
        metadata.push(quote!(#id=__p::Field{key:#key,required:#required}));
        let value = if let Some(path) = &o.with {
            quote!(&#path::encode(&self.#member))
        } else {
            quote!(&self.#member)
        };
        let put = quote!(__p::encode::field(b,&mut state,Fields::#id.get().key,#value,__p::Mode::Field)?;);
        write.push(if let Some(skip) = o.skip {
            quote!(if !#skip(&self.#member){#put})
        } else {
            put
        });
        let get = if let Some(path) = o.with {
            quote!(#path::decode(v)?)
        } else if let Some(path) = o.read {
            quote!(#path(v)?)
        } else {
            quote!(v.decode()?)
        };
        read.push(quote!(h if h==Fields::#id=>out.#member=#get));
        ids.push(id);
    }
    let read_fields = if ids.is_empty() {
        quote!(input.entries(|_,_|Ok(()))?;)
    } else {
        quote! {
            __p::read_fields(input,[#(Fields::#ids),*],|field,v|{
                match field {#(#read,)* _=>unreachable!()}
                Ok(())
            })?;
        }
    };
    Ok((
        quote! {__p::static_objects!{struct Fields(u8):__p::Field{#(#metadata,)*}}},
        quote! {let mut state=b.begin_dict()?;#(#write)* b.end(state).map(Some)},
        quote! {let mut out=Self::default();#read_fields Ok(out)},
    ))
}

fn enumeration(item: &DeriveInput, e: &syn::DataEnum, opts: &Options) -> syn::Result<Parts> {
    let mut write = Vec::new();
    let mut read = Vec::new();
    let mut fallback = quote!(Err(__p::Error::unknown(&tag)));
    if opts.repr {
        let ty = item
            .attrs
            .iter()
            .find(|a| a.path().is_ident("repr"))
            .ok_or_else(|| syn::Error::new_spanned(&item.ident, "missing repr"))?
            .parse_args::<Type>()?;
        let variants = e.variants.iter().map(|v| &v.ident);
        return Ok((
            quote!(),
            quote!(__p::Encode::encode(&(*self as #ty),b,mode)),
            quote! {
                let value=input.decode::<#ty>()?;
                #(if value==Self::#variants as #ty{return Ok(Self::#variants)})*
                Err(__p::Error::invalid(value,stringify!(#ty)))
            },
        ));
    }
    for v in &e.variants {
        let id = &v.ident;
        let o = options(&v.attrs)?;
        let key = o.rename.unwrap_or_else(|| {
            let mut s = id.to_string().trim_start_matches("r#").to_owned();
            if !opts.external
                && let Some(first) = s.get_mut(..1)
            {
                first.make_ascii_lowercase()
            }
            s
        });
        match &v.fields {
            Fields::Unit if opts.untagged => {
                write.push(quote!(Self::#id=>__p::Encode::encode(&(),b,mode)));
                // An untagged unit requires a unit input. Plist strings are
                // strings when buffering an untagged value, including "".
            }
            Fields::Unit => {
                write.push(quote!(Self::#id=>__p::Encode::encode(#key,b,mode)));
                let accept = quote!({if let Some(v)=payload{v.decode::<()>()?;} Ok(Self::#id)});
                if o.other {
                    fallback = accept.clone()
                }
                read.push(quote!(#key=>#accept));
            }
            Fields::Unnamed(f) if f.unnamed.len() == 1 => {
                if opts.untagged {
                    write.push(quote!(Self::#id(v)=>__p::Encode::encode(v,b,mode)));
                    read.push(quote!(if let Ok(v)=input.decode(){return Ok(Self::#id(v))}));
                } else {
                    write.push(quote!(Self::#id(v)=>__p::encode::named(b,#key,v,mode)));
                    read.push(quote!(#key=>payload.ok_or_else(||__p::Error::Message("invalid type: unit variant, expected newtype variant".into()))?.decode().map(Self::#id)));
                }
            }
            _ => return Err(syn::Error::new_spanned(v, "expected a unit or newtype variant")),
        }
    }
    let name = &item.ident;
    let decode = if opts.untagged {
        quote! {
            #(#read)*
            Err(__p::Error::Message(concat!("data did not match any variant of untagged enum ",stringify!(#name)).into()))
        }
    } else {
        quote! {
            let (tag,payload)=input.variant()?;
            match tag.as_ref(){#(#read,)* _=>#fallback}
        }
    };
    Ok((quote!(), quote!(match self {#(#write,)*}), decode))
}
