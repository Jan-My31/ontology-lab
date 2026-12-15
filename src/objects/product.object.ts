import { ObjectSchema, Field } from '@objectstack/spec/data';

/**
 * Product — what an order delivers.
 *
 * One of the five objects in the order-delivery domain: Order / Customer
 * (the starter's Company) / Product / ProductionPlan / ProductionLine.
 * `lead_time_days` is the number the delivery-risk function reads first.
 */
export const product = ObjectSchema.create({
  name: 'order_lab_product',
  label: 'Product',
  pluralLabel: 'Products',
  sharingModel: 'public_read_write',
  icon: 'package',
  color: 'purple',
  nameField: 'name',
  highlightFields: ['sku', 'category', 'unit_price', 'lead_time_days'],

  fields: {
    name: Field.text({ label: 'Product Name', required: true, searchable: true, maxLength: 200 }),
    sku: Field.text({ label: 'SKU', searchable: true, maxLength: 64 }),
    category: Field.select({
      label: 'Category',
      options: [
        { label: 'Finished Goods', value: 'finished_goods', default: true },
        { label: 'Component', value: 'component' },
        { label: 'Spare Part', value: 'spare_part' },
      ],
    }),
    unit_price: Field.currency({ label: 'Unit Price' }),
    lead_time_days: Field.number({ label: 'Lead Time (days)', min: 0 }),
  },

  fieldGroups: [
    { key: 'basic', label: 'Basic', fields: ['name', 'sku', 'category'] },
    { key: 'planning', label: 'Planning', fields: ['unit_price', 'lead_time_days'] },
  ],
});

export default product;
